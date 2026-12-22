//! Composer input: cursor placement, growth, editing bindings, and history.

use crate::tui_rendering::support::{
    PANDA, WorkspaceDir, buffer_rows, connected_application, enter_active_session, enter_session,
    failed_session_snapshot, rendered_application_buffer, rendered_application_cursor_at,
    rendered_application_rows, rendered_application_rows_at, text_position, type_terminal_text,
    workspace_dir,
};
use crossterm::event::{
    Event as InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Position;
use shaman::{
    managed_client::{ManagedEvent, SessionEvent},
    protocol::{
        AgentSelection, ContextFill, Cost, CostBasis, CostTotal, ModelId, NativeMeter, PromptId,
        ProviderId, SessionChange, SessionId, SessionRevision, SessionUpdate, SkillCatalog,
        SkillCatalogCapabilities, SkillCatalogRequest, SkillCatalogStatus, SkillDescriptor,
        SkillId, SkillPromptDelivery, Turn, TurnId, TurnStatus, Usage, UsageTotal,
    },
    tui::{
        Application, ApplicationEvent, ApplicationTransition, CommandId, command_for_terminal_event,
    },
};
use uuid::Uuid;

use crate::tui_rendering::support::ready_health;

#[test]
fn session_composer_footer_uses_persisted_context_and_cost_across_all_turn_outcomes() {
    let workspace = workspace_dir();
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Measure the whole session",
        workspace.path(),
    );
    snapshot.turns[0].usage = Some(Usage {
        fresh_input_tokens: Some(10_000),
        cache_read_tokens: Some(100_000),
        output_tokens: Some(5_000),
        reasoning_tokens: Some(3_000),
        native_meter: NativeMeter::from_units(7.25),
        ..Usage::default()
    });
    snapshot.turns[0].cost = Cost::from_usd(0.31);
    snapshot.turns[0].cost_basis = Some(CostBasis::Reported);
    snapshot.turns.push(Turn {
        id: TurnId::new(),
        prompt_id: Some(snapshot.prompts[0].id),
        compaction_requested: None,
        agent: None,
        status: TurnStatus::Interrupted,
        started_at: None,
        settled_at: None,
        last_output_at: None,
        usage: Some(Usage {
            fresh_input_tokens: Some(10_000),
            cache_write_tokens: Some(50_000),
            output_tokens: Some(8_000),
            reasoning_tokens: Some(2_000),
            ..Usage::default()
        }),
        cost: Cost::from_usd(0.52),
        cost_basis: Some(CostBasis::Reported),
        cost_details: None,
        model_shares: Vec::new(),
    });

    snapshot.session.context_fill = Some(ContextFill {
        occupied_tokens: 12_400,
        capacity_tokens: Some(200_000),
    });
    let mut current_client = connected_application(workspace.path());
    current_client
        .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
        .expect("open the measured session");
    let current_screen = rendered_application_rows(&current_client).join("\n");
    let mut reloaded_client = Application::new(workspace.path(), Default::default());
    reloaded_client
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("restore the persisted session in a fresh client");
    let reloaded_screen = rendered_application_rows(&reloaded_client).join("\n");

    for (client, screen) in [
        ("current", current_screen.as_str()),
        ("reloaded", reloaded_screen.as_str()),
    ] {
        assert!(
            screen.contains("12.4K (6%) · $0.83"),
            "the {client} client totals failed and interrupted turns from the snapshot: {screen}"
        );
        assert!(
            !screen.contains("188K"),
            "cache traffic is excluded from the blended total: {screen}"
        );
        assert!(
            !screen.contains("7.25"),
            "the provider-native premium-request meter has no footer surface: {screen}"
        );
    }
}

#[test]
fn session_composer_footer_updates_with_active_turn_usage_and_hides_unknown_cost() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let (session_id, snapshot, turn_id) = enter_active_session(&mut application, workspace.path());
    let rows = rendered_application_rows(&application);
    let without_usage = rows.last().expect("Session footer is rendered");
    assert!(!without_usage.contains("tokens"));
    assert!(!without_usage.contains('$'));

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(snapshot.revision.0 + 1),
                changes: vec![
                    SessionChange::ContextFillChanged {
                        context_fill: Some(ContextFill {
                            occupied_tokens: 12_400,
                            capacity_tokens: Some(200_000),
                        }),
                    },
                    SessionChange::TurnUsageChanged {
                        turn_id,
                        usage: Usage {
                            fresh_input_tokens: Some(1_200),
                            cache_read_tokens: Some(8_000),
                            output_tokens: Some(900),
                            reasoning_tokens: Some(2_100),
                            ..Usage::default()
                        },
                        cost: None,
                        cost_basis: None,
                        cost_coverage: None,
                        cost_is_partial: true,
                        cost_recorded_at: None,
                        model_shares: Vec::new(),
                    },
                ],
            },
        )))
        .expect("record active turn usage");

    let updated = rendered_application_rows(&application).join("\n");
    assert!(
        updated.contains("12.4K (6%)"),
        "the footer updates from the shared session projection: {updated}"
    );
    assert!(!updated.contains("12.2K"));
    assert!(
        !updated.contains("$0.00"),
        "unknown cost is absent rather than fabricated as zero: {updated}"
    );
}

#[test]
fn session_composer_footer_retains_own_context_when_subagent_cost_rolls_up() {
    let workspace = workspace_dir();
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Delegate the reading",
        workspace.path(),
    );
    snapshot.session.context_fill = Some(ContextFill {
        occupied_tokens: 1000,
        capacity_tokens: Some(10000),
    });
    let session_id = snapshot.session.id;
    snapshot.turns[0].usage = Some(Usage {
        fresh_input_tokens: Some(10_000),
        output_tokens: Some(5_000),
        ..Usage::default()
    });
    snapshot.turns[0].cost = Cost::from_usd(0.31);
    snapshot.turns[0].cost_basis = Some(CostBasis::Reported);
    let settled = |usd| {
        Cost::from_usd(usd).map(|cost| CostTotal {
            cost,
            is_partial: false,
        })
    };
    snapshot.total_cost = settled(0.31);
    snapshot.own_cost = settled(0.31);

    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
        .expect("open the delegating session");
    let before = rendered_application_rows(&application).join("\n");
    assert!(
        before.contains("1K (10%) · $0.31") && !before.contains("($0.31)"),
        "the footer starts on what the session itself consumed, stated once: {before}"
    );

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(snapshot.revision.0 + 1),
                changes: vec![
                    SessionChange::SubagentUsageChanged {
                        subagent_usage: Some(UsageTotal {
                            fresh_input_tokens: Some(4_000),
                            cache_read_tokens: Some(60_000),
                            output_tokens: Some(1_000),
                            cost: Cost::from_usd(0.12),
                            ..UsageTotal::default()
                        }),
                    },
                    SessionChange::TotalCostChanged {
                        total_cost: settled(0.43),
                        own_cost: settled(0.31),
                    },
                ],
            },
        )))
        .expect("roll the subagent subtree up into the session");

    let after = rendered_application_rows(&application).join("\n");
    assert!(
        after.contains("1K (10%) · $0.31 ($0.43)"),
        "delegated work joins the tree cost, bracketed after the session's own: {after}"
    );
    assert!(
        !after.contains("80K"),
        "a subagent's cache traffic is left out of the blended total too: {after}"
    );
}

#[test]
fn composer_cursor_tracks_empty_unicode_and_multiline_input() {
    let mut application = Application::default();
    let empty = rendered_application_buffer(&application, 80, 15);
    let placeholder = text_position(&empty, "Type a prompt, run a /command, use a $skill");
    let screen = rendered_application_rows(&application).join("\n");
    assert!(!screen.contains(" Prompt "));
    assert!(!screen.contains("Enter submit"));
    assert_eq!(
        rendered_application_cursor_at(&application, 80, 15),
        Position::new(placeholder.0, placeholder.1)
    );

    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "a🙂β\nsecond".to_owned(),
        )))
        .expect("type multiline Unicode prompt");
    let multiline = rendered_application_buffer(&application, 80, 15);
    let second = text_position(&multiline, "second");
    assert_eq!(
        rendered_application_cursor_at(&application, 80, 15),
        Position::new(second.0 + 6, second.1)
    );

    application
        .handle_event(ApplicationEvent::Command(CommandId::MoveCursorLeft))
        .expect("move cursor within the second line");
    assert_eq!(
        rendered_application_cursor_at(&application, 80, 15),
        Position::new(second.0 + 5, second.1)
    );

    for _ in 0..7 {
        application
            .handle_event(ApplicationEvent::Command(CommandId::MoveCursorLeft))
            .expect("move cursor onto the Unicode first line");
    }
    let first = text_position(&multiline, "a🙂");
    assert_eq!(
        rendered_application_cursor_at(&application, 80, 15),
        Position::new(first.0 + 3, first.1),
        "the emoji occupies two terminal cells"
    );
}

#[test]
fn skill_completion_replaces_only_the_query_binds_it_and_keeps_the_prompt_open() {
    let workspace = workspace_dir();
    let selection = AgentSelection {
        provider: ProviderId::new("codex"),
        model: ModelId::new("gpt-fixture"),
        options: Vec::new(),
    };
    let mut application = Application::new(workspace.path(), Default::default());
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(Uuid::new_v4(), 42).with_new_session_agent_selection(Some(selection)),
        )))
        .expect("connect application");
    let request = SkillCatalogRequest {
        provider: ProviderId::new("codex"),
        execution_directory: shaman::protocol::ExecutionDirectory {
            path: workspace.path().to_owned(),
        },
    };
    let skill = SkillDescriptor {
        id: SkillId::new("opaque-review-id"),
        name: "review".to_owned(),
        description: "Review the current change".to_owned(),
        scope: Some("Workspace".to_owned()),
    };
    application
        .handle_event(ApplicationEvent::SkillsListed {
            request: request.clone(),
            catalog: SkillCatalog {
                provider: request.provider.clone(),
                execution_directory: request.execution_directory.clone(),
                skills: vec![skill.clone()],
                capabilities: SkillCatalogCapabilities {
                    max_distinct_invocations: None,
                    supported_deliveries: vec![SkillPromptDelivery::Initial],
                },
                status: SkillCatalogStatus::Fresh { warning: None },
            },
        })
        .expect("load skill catalog");

    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "Please $rev".to_owned(),
        )))
        .expect("type a skill query");
    let completion = rendered_application_rows(&application).join("\n");
    assert!(completion.contains(" Skills "));
    assert!(completion.contains("$review"));
    assert!(!completion.contains(" Commands "));

    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(
                CommandId::ConfirmSelectedCompletion,
            ))
            .expect("confirm skill completion"),
        ApplicationTransition::Continue,
        "Skill confirmation edits without submitting"
    );
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "improve this".to_owned(),
        )))
        .expect("finish the prompt");
    let ApplicationTransition::CreateSession(created) = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("submit prompt")
    else {
        panic!("Skill prompt should create a session");
    };
    assert_eq!(created.prompt.text, "Please $review improve this");
    assert_eq!(created.prompt.skill_invocations.len(), 1);
    assert_eq!(created.prompt.skill_invocations[0].skill_id, skill.id);
    assert_eq!(created.prompt.skill_invocations[0].name, "review");
    assert_eq!(created.prompt.skill_invocations[0].span.start, 7);
    assert_eq!(created.prompt.skill_invocations[0].span.end, 14);
}

#[test]
fn exact_typed_and_pasted_skill_markers_bind_without_completion_and_keep_punctuation() {
    let (_workspace, mut application) = application_with_skills(
        vec![SkillDescriptor {
            id: SkillId::new("opaque-review-id"),
            name: "Review".to_owned(),
            description: "Review the current change".to_owned(),
            scope: Some("Workspace".to_owned()),
        }],
        None,
    );

    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "Use $review,".to_owned(),
        )))
        .expect("type an exact marker");
    application
        .handle_event(ApplicationEvent::Command(CommandId::PasteText(
            " then $REVIEW.\"".to_owned(),
        )))
        .expect("paste another exact marker");
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains(" Skills "),
        "paste must not open skill completion"
    );

    let ApplicationTransition::CreateSession(created) = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("submit manually bound skills")
    else {
        panic!("exact markers should produce a bound prompt");
    };
    assert_eq!(created.prompt.text, "Use $review, then $REVIEW.\"");
    assert_eq!(created.prompt.skill_invocations.len(), 2);
    assert_eq!(created.prompt.skill_invocations[0].name, "Review");
    assert_eq!(created.prompt.skill_invocations[0].span.start, 4);
    assert_eq!(created.prompt.skill_invocations[0].span.end, 11);
    assert_eq!(created.prompt.skill_invocations[1].name, "Review");
    assert_eq!(created.prompt.skill_invocations[1].span.start, 18);
    assert_eq!(created.prompt.skill_invocations[1].span.end, 25);
}

#[test]
fn continued_typing_recomputes_manual_markers_before_final_resolution() {
    let review = SkillDescriptor {
        id: SkillId::new("review-id"),
        name: "review".to_owned(),
        description: "Review guidance".to_owned(),
        scope: None,
    };
    let lint = SkillDescriptor {
        id: SkillId::new("lint-id"),
        name: "lint".to_owned(),
        description: "General lint guidance".to_owned(),
        scope: None,
    };
    let lint_rust = SkillDescriptor {
        id: SkillId::new("lint-rust-id"),
        name: "lint.rs".to_owned(),
        description: "Rust lint guidance".to_owned(),
        scope: None,
    };

    let (_workspace, mut unknown) = application_with_skills(vec![review], None);
    type_terminal_text(&mut unknown, "$reviewer");
    let ApplicationTransition::CreateSession(created) = unknown
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("submit a longer unknown token")
    else {
        panic!("longer unknown token remains an ordinary prompt");
    };
    assert!(created.prompt.skill_invocations.is_empty());

    let (_workspace, mut longest) = application_with_skills(vec![lint, lint_rust.clone()], None);
    type_terminal_text(&mut longest, "$lint.rs,");
    let ApplicationTransition::CreateSession(created) = longest
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("submit the longest marker")
    else {
        panic!("longest marker creates a skill-bearing prompt");
    };
    assert_eq!(created.prompt.skill_invocations.len(), 1);
    assert_eq!(created.prompt.skill_invocations[0].skill_id, lint_rust.id);
    assert_eq!(created.prompt.skill_invocations[0].span.start, 0);
    assert_eq!(created.prompt.skill_invocations[0].span.end, 8);

    let unicode = SkillDescriptor {
        id: SkillId::new("unicode-id"),
        name: "Über".to_owned(),
        description: "Unicode guidance".to_owned(),
        scope: None,
    };
    let (_workspace, mut suffix_and_case) = application_with_skills(
        vec![
            SkillDescriptor {
                id: SkillId::new("lint-id"),
                name: "lint".to_owned(),
                description: "General lint guidance".to_owned(),
                scope: None,
            },
            unicode.clone(),
        ],
        None,
    );
    suffix_and_case
        .handle_event(ApplicationEvent::Command(CommandId::PasteText(
            "$lint.rs then $über".to_owned(),
        )))
        .expect("paste a suffix and Unicode case variant");
    let ApplicationTransition::CreateSession(created) = suffix_and_case
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("resolve only the exact Unicode marker")
    else {
        panic!("Unicode marker creates a skill-bearing prompt");
    };
    assert_eq!(created.prompt.skill_invocations.len(), 1);
    assert_eq!(created.prompt.skill_invocations[0].skill_id, unicode.id);
    assert_eq!(created.prompt.skill_invocations[0].name, "Über");
}

#[test]
fn skill_completion_follows_the_active_token_and_escape_dismisses_until_it_ends() {
    let (_workspace, mut application) = application_with_skills(
        vec![
            SkillDescriptor {
                id: SkillId::new("opaque-review-id"),
                name: "review".to_owned(),
                description: "Review the current change".to_owned(),
                scope: None,
            },
            SkillDescriptor {
                id: SkillId::new("price-shaped-id"),
                name: ".99".to_owned(),
                description: "A deliberately price-shaped fixture".to_owned(),
                scope: None,
            },
        ],
        None,
    );

    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "first line\n($rev".to_owned(),
        )))
        .expect("type a multiline skill query after punctuation");
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains(" Skills ")
    );
    application
        .handle_event(ApplicationEvent::Command(CommandId::DismissCompletion))
        .expect("dismiss the active skill token");
    application
        .handle_event(ApplicationEvent::Command(CommandId::PasteText(
            "i".to_owned(),
        )))
        .expect("paste into the dismissed token");
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "e".to_owned(),
        )))
        .expect("continue typing after the paste");
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains(" Skills "),
        "Escape dismissal lasts for the active token"
    );
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            " $rev".to_owned(),
        )))
        .expect("begin another skill token");
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains(" Skills "),
        "a later token gets its own completion"
    );

    for literal in ["word$rev", "${review}", "$(review)", "$12.00", "$.99"] {
        application
            .handle_event(ApplicationEvent::Command(CommandId::ClearOrExit))
            .expect("clear the draft");
        application
            .handle_event(ApplicationEvent::Command(CommandId::InsertText(
                literal.to_owned(),
            )))
            .expect("type literal dollar text");
        assert!(
            !rendered_application_rows(&application)
                .join("\n")
                .contains(" Skills "),
            "{literal:?} is not a skill query"
        );
    }
}

#[test]
fn unicode_equivalent_skill_names_are_ambiguous() {
    let (_workspace, mut application) = application_with_skills(
        vec![
            SkillDescriptor {
                id: SkillId::new("composed-id"),
                name: "İ".to_owned(),
                description: "Composed spelling".to_owned(),
                scope: None,
            },
            SkillDescriptor {
                id: SkillId::new("decomposed-id"),
                name: "i\u{307}".to_owned(),
                description: "Decomposed spelling".to_owned(),
                scope: None,
            },
        ],
        None,
    );
    application
        .handle_event(ApplicationEvent::Command(CommandId::PasteText(
            "$i\u{307}".to_owned(),
        )))
        .expect("paste a Unicode-equivalent marker");

    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
            .expect("reject the ambiguous marker"),
        ApplicationTransition::Continue
    );
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("multiple skills named")
    );
}

#[test]
fn longest_exact_marker_is_accented_while_ambiguous_input_is_rejected_in_place() {
    let (_workspace, mut application) = application_with_skills(
        vec![
            SkillDescriptor {
                id: SkillId::new("lint-short"),
                name: "lint".to_owned(),
                description: "Lint broadly".to_owned(),
                scope: None,
            },
            SkillDescriptor {
                id: SkillId::new("lint-rust"),
                name: "lint.rs".to_owned(),
                description: "Lint Rust".to_owned(),
                scope: None,
            },
            SkillDescriptor {
                id: SkillId::new("review-personal"),
                name: "review".to_owned(),
                description: "Personal review".to_owned(),
                scope: Some("Personal".to_owned()),
            },
            SkillDescriptor {
                id: SkillId::new("review-workspace"),
                name: "Review".to_owned(),
                description: "Workspace review".to_owned(),
                scope: Some("Workspace".to_owned()),
            },
        ],
        None,
    );
    application
        .handle_event(ApplicationEvent::Command(CommandId::PasteText(
            "Run $lint.rs, then $review".to_owned(),
        )))
        .expect("paste exact and ambiguous markers");

    let buffer = rendered_application_buffer(&application, 80, 15);
    for (marker, color) in [("$lint.rs", PANDA.primary), ("$review", PANDA.error)] {
        let cells = buffer
            .content()
            .windows(marker.len())
            .find(|window| window.iter().map(|cell| cell.symbol()).collect::<String>() == marker)
            .unwrap_or_else(|| panic!("rendered composer contains {marker}"));
        assert!(
            cells.iter().all(|cell| cell.fg == color),
            "{marker} uses its semantic marker treatment"
        );
    }

    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
            .expect("reject ambiguous prompt"),
        ApplicationTransition::Continue
    );
    let rejected = rendered_application_rows(&application).join("\n");
    assert!(rejected.contains("Run $lint.rs, then $review"));
    assert!(rejected.contains("multiple skills named `review`"));
}

#[test]
fn skill_bindings_follow_outside_edits_and_same_named_replacements_stay_stale() {
    let review = SkillDescriptor {
        id: SkillId::new("review-original"),
        name: "review".to_owned(),
        description: "Review the current change".to_owned(),
        scope: None,
    };
    let (_workspace, mut edited) = application_with_skills(vec![review.clone()], None);
    edited
        .handle_event(ApplicationEvent::Command(CommandId::PasteText(
            "Use $review now".to_owned(),
        )))
        .expect("paste a bound prompt");
    for _ in 0.."Use $review now".chars().count() {
        edited
            .handle_event(ApplicationEvent::Command(CommandId::MoveCursorLeft))
            .expect("move before the marker");
    }
    edited
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            ">".to_owned(),
        )))
        .expect("edit wholly before the marker");
    for _ in 0.."Use $review now".chars().count() {
        edited
            .handle_event(ApplicationEvent::Command(CommandId::MoveCursorRight))
            .expect("move after the marker");
    }
    edited
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "!".to_owned(),
        )))
        .expect("edit wholly after the marker");
    let ApplicationTransition::CreateSession(created) = edited
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("submit rebased binding")
    else {
        panic!("outside edits preserve a valid skill prompt");
    };
    assert_eq!(created.prompt.text, ">Use $review now!");
    assert_eq!(created.prompt.skill_invocations.len(), 1);
    assert_eq!(created.prompt.skill_invocations[0].span.start, 5);
    assert_eq!(created.prompt.skill_invocations[0].span.end, 12);

    let (workspace, mut stale) = application_with_skills(vec![review], None);
    stale
        .handle_event(ApplicationEvent::Command(CommandId::PasteText(
            "$review keep this draft".to_owned(),
        )))
        .expect("paste a bound prompt");
    let request = SkillCatalogRequest {
        provider: ProviderId::new("codex"),
        execution_directory: shaman::protocol::ExecutionDirectory {
            path: workspace.path().to_owned(),
        },
    };
    stale
        .handle_event(ApplicationEvent::SkillsListed {
            request: request.clone(),
            catalog: SkillCatalog {
                provider: request.provider,
                execution_directory: request.execution_directory,
                skills: vec![SkillDescriptor {
                    id: SkillId::new("review-replacement"),
                    name: "review".to_owned(),
                    description: "Different instructions".to_owned(),
                    scope: None,
                }],
                capabilities: SkillCatalogCapabilities {
                    max_distinct_invocations: None,
                    supported_deliveries: vec![SkillPromptDelivery::Initial],
                },
                status: SkillCatalogStatus::Fresh { warning: None },
            },
        })
        .expect("replace the catalog identity");
    let stale_buffer = rendered_application_buffer(&stale, 80, 15);
    let marker = stale_buffer
        .content()
        .windows(7)
        .find(|window| window.iter().map(|cell| cell.symbol()).collect::<String>() == "$review")
        .expect("stale marker remains visible");
    assert!(marker.iter().all(|cell| cell.fg == PANDA.error));
    assert_eq!(
        stale
            .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
            .expect("reject stale binding"),
        ApplicationTransition::Continue
    );
    let rejected = rendered_application_rows(&stale).join("\n");
    assert!(rejected.contains("$review keep this draft"));
    assert!(rejected.contains("stale"));
}

#[test]
fn skill_completion_details_the_selected_skill_beside_the_list_and_copies_it_as_written() {
    use shaman::protocol::{EffectiveSettings, SidebarVisibility, TextSelectionCopy};

    const DESCRIPTION: &str = "Review the current change for correctness, clarity, and missing tests. This \
         explanation runs longer than one list row so its closing advice stays readable.";
    let review = SkillDescriptor {
        id: SkillId::new("review-id"),
        name: "review".to_owned(),
        description: DESCRIPTION.to_owned(),
        scope: Some("Workspace".to_owned()),
    };
    let test = SkillDescriptor {
        id: SkillId::new("test-id"),
        name: "test".to_owned(),
        description: "Test the change".to_owned(),
        scope: None,
    };
    let (_workspace, mut application) = application_with_skills(vec![review, test], None);
    let mut settings = EffectiveSettings::default();
    settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
    settings.text_selection.copy = TextSelectionCopy::Release;
    crate::tui_rendering::support::deliver_settings(&mut application, settings);
    type_terminal_text(&mut application, "$");

    let buffer = rendered_application_buffer(&application, 120, 30);
    let name = text_position(&buffer, "$review");
    let scope = text_position(&buffer, "Workspace");
    let start = text_position(&buffer, "Review the current");
    let tail = text_position(&buffer, "readable.");
    assert!(
        start.0 > name.0 + "$review".len() as u16 && start.1 < tail.1,
        "the description wraps whole in a pane beside the list"
    );
    assert_eq!(scope.0, start.0, "the scope is detailed in the pane");
    assert_eq!(
        super::selection::drag(
            &mut application,
            start,
            (tail.0 + "readable.".len() as u16 - 1, tail.1),
        ),
        ApplicationTransition::CopyToClipboard(DESCRIPTION.into()),
    );

    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::NONE,
        )))
        .expect("select the next skill");
    let moved = rendered_application_rows_at(&application, 120, 30).join("\n");
    assert!(moved.contains("Test the change"));
    assert!(!moved.contains("Review the current"));

    let narrow = rendered_application_rows_at(&application, 60, 30).join("\n");
    assert!(
        narrow.contains("$review  Review the current"),
        "a narrow composer keeps the one-line rows: {narrow}"
    );
}

#[test]
fn a_catalog_warning_spans_the_split_skill_completion_beneath_the_list_and_pane() {
    const WARNING: &str = "Some skills failed to load: review/SKILL.md has no description";
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(Uuid::new_v4(), 42).with_new_session_agent_selection(Some(
                AgentSelection {
                    provider: ProviderId::new("codex"),
                    model: ModelId::new("gpt-fixture"),
                    options: Vec::new(),
                },
            )),
        )))
        .expect("connect application");
    let request = SkillCatalogRequest {
        provider: ProviderId::new("codex"),
        execution_directory: shaman::protocol::ExecutionDirectory {
            path: workspace.path().to_owned(),
        },
    };
    application
        .handle_event(ApplicationEvent::SkillsListed {
            request: request.clone(),
            catalog: SkillCatalog {
                provider: request.provider,
                execution_directory: request.execution_directory,
                skills: vec![SkillDescriptor {
                    id: SkillId::new("test-id"),
                    name: "test".to_owned(),
                    description: "Test the change".to_owned(),
                    scope: None,
                }],
                capabilities: SkillCatalogCapabilities {
                    max_distinct_invocations: None,
                    supported_deliveries: vec![SkillPromptDelivery::Initial],
                },
                status: SkillCatalogStatus::Fresh {
                    warning: Some(WARNING.to_owned()),
                },
            },
        })
        .expect("load skill catalog");
    type_terminal_text(&mut application, "$");

    let buffer = rendered_application_buffer(&application, 120, 30);
    let rows = buffer_rows(&buffer);
    let name = text_position(&buffer, "$test");
    let description = text_position(&buffer, "Test the change");
    let warning = text_position(&buffer, WARNING);
    assert!(description.0 > name.0, "the pane stands beside the list");
    assert_eq!(warning.0, name.0, "the warning starts at the list's column");
    assert!(
        warning.1 > description.1,
        "the warning reads whole beneath the list and pane: {rows:#?}"
    );
}

#[test]
fn provider_limit_disables_new_choices_and_rejects_manual_over_limit_input() {
    let review = SkillDescriptor {
        id: SkillId::new("review-id"),
        name: "review".to_owned(),
        description: "Audit".to_owned(),
        scope: None,
    };
    let test = SkillDescriptor {
        id: SkillId::new("test-id"),
        name: "test".to_owned(),
        description: "Test the change".to_owned(),
        scope: None,
    };
    let (_workspace, mut application) = application_with_skills(vec![review, test], Some(1));
    application
        .handle_event(ApplicationEvent::Command(CommandId::PasteText(
            "$review ".to_owned(),
        )))
        .expect("paste the first distinct skill");
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "$tes".to_owned(),
        )))
        .expect("query another distinct skill");
    let limited = rendered_application_rows(&application).join("\n");
    assert!(limited.contains("$test"));
    assert!(limited.contains("limit reached"));
    application
        .handle_event(ApplicationEvent::Command(
            CommandId::ConfirmSelectedCompletion,
        ))
        .expect("disabled choice cannot be selected");
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "t".to_owned(),
        )))
        .expect("manual over-limit input remains editable");
    let exact_limit = rendered_application_rows(&application).join("\n");
    assert!(exact_limit.contains("$test"));
    assert!(
        exact_limit.contains("limit reached"),
        "an exact manually bound over-limit choice remains disabled"
    );
    application
        .handle_event(ApplicationEvent::Command(
            CommandId::ConfirmSelectedCompletion,
        ))
        .expect("exact disabled choice still cannot be selected");
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
            .expect("reject over-limit prompt atomically"),
        ApplicationTransition::Continue
    );
    let rejected = rendered_application_rows(&application).join("\n");
    assert!(rejected.contains("$review $test"));
    assert!(
        rejected.contains("supports at most 1 distinct skill"),
        "{rejected}"
    );
}

#[test]
fn repeated_skill_markers_keep_first_appearance_order_in_the_prompt() {
    let alpha = SkillDescriptor {
        id: SkillId::new("alpha-id"),
        name: "alpha".to_owned(),
        description: "Alpha guidance".to_owned(),
        scope: None,
    };
    let beta = SkillDescriptor {
        id: SkillId::new("beta-id"),
        name: "beta".to_owned(),
        description: "Beta guidance".to_owned(),
        scope: None,
    };
    let (_workspace, mut application) =
        application_with_skills(vec![alpha.clone(), beta.clone()], None);
    application
        .handle_event(ApplicationEvent::Command(CommandId::PasteText(
            "$beta then $alpha and $beta".to_owned(),
        )))
        .expect("paste repeated skills");
    let ApplicationTransition::CreateSession(created) = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("submit repeated skills")
    else {
        panic!("valid repeated skills create a session");
    };
    assert_eq!(
        created
            .prompt
            .skill_invocations
            .iter()
            .map(|invocation| invocation.skill_id.clone())
            .collect::<Vec<_>>(),
        vec![beta.id.clone(), alpha.id, beta.id]
    );
    assert_eq!(created.prompt.text.matches('$').count(), 3);
}

#[test]
fn history_restoration_resolves_exact_skills_without_opening_completion() {
    let review = SkillDescriptor {
        id: SkillId::new("review-id"),
        name: "review".to_owned(),
        description: "Review guidance".to_owned(),
        scope: None,
    };
    let (workspace, mut application) = application_with_skills(vec![review.clone()], None);
    application
        .handle_event(ApplicationEvent::Command(CommandId::PasteText(
            "$review".to_owned(),
        )))
        .expect("paste the first prompt");
    let ApplicationTransition::CreateSession(created) = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("submit the first prompt")
    else {
        panic!("first prompt creates a session");
    };
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        created.prompt.id,
        &created.prompt.text,
        workspace.path(),
    );
    snapshot.session.agent_selection = Some(AgentSelection {
        provider: ProviderId::new("codex"),
        model: ModelId::new("gpt-fixture"),
        options: Vec::new(),
    });
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(snapshot)))
        .expect("enter the created session");
    application
        .handle_event(ApplicationEvent::Command(CommandId::HistoryPrevious))
        .expect("restore the prior prompt");
    let restored = rendered_application_rows(&application).join("\n");
    assert!(restored.contains("$review"));
    assert!(
        !restored.contains(" Skills "),
        "history restoration must not open completion"
    );
    let ApplicationTransition::AdmitPrompt { request, .. } = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("resubmit restored prompt")
    else {
        panic!("restored prompt is admitted to the session");
    };
    assert_eq!(request.prompt.skill_invocations.len(), 1);
    assert_eq!(request.prompt.skill_invocations[0].skill_id, review.id);
}

#[test]
fn intersecting_a_binding_invalidates_it_and_unknown_dollar_tokens_stay_literal() {
    let review = SkillDescriptor {
        id: SkillId::new("review-id"),
        name: "review".to_owned(),
        description: "Review guidance".to_owned(),
        scope: None,
    };
    let (_workspace, mut application) = application_with_skills(vec![review], None);
    application
        .handle_event(ApplicationEvent::Command(CommandId::PasteText(
            "$unknown and $review".to_owned(),
        )))
        .expect("paste unknown and known markers");
    application
        .handle_event(ApplicationEvent::Command(CommandId::DeleteBackward))
        .expect("edit inside the known marker");
    let buffer = rendered_application_buffer(&application, 80, 15);
    for literal in ["$unknown", "$revie"] {
        let cells = buffer
            .content()
            .windows(literal.len())
            .find(|window| window.iter().map(|cell| cell.symbol()).collect::<String>() == literal)
            .unwrap_or_else(|| panic!("rendered composer contains {literal}"));
        assert!(
            cells.iter().all(|cell| cell.fg == PANDA.text),
            "unknown and incomplete dollar text keeps normal styling"
        );
    }
    let ApplicationTransition::CreateSession(created) = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("submit literal dollar text")
    else {
        panic!("unknown and invalidated markers remain an ordinary prompt");
    };
    assert_eq!(created.prompt.text, "$unknown and $revie");
    assert!(created.prompt.skill_invocations.is_empty());
}

#[test]
fn rejected_admission_restores_the_complete_skill_bearing_draft() {
    let review = SkillDescriptor {
        id: SkillId::new("review-id"),
        name: "review".to_owned(),
        description: "Review guidance".to_owned(),
        scope: None,
    };
    let (workspace, mut application) = application_with_skills(vec![review.clone()], None);
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "Initial prompt".to_owned(),
        )))
        .expect("type the first prompt");
    let ApplicationTransition::CreateSession(initial) = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("submit the first prompt")
    else {
        panic!("first prompt creates a session");
    };
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        initial.prompt.id,
        &initial.prompt.text,
        workspace.path(),
    );
    snapshot.session.agent_selection = Some(AgentSelection {
        provider: ProviderId::new("codex"),
        model: ModelId::new("test-model"),
        options: Vec::new(),
    });
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(snapshot)))
        .expect("enter the created session");

    application
        .handle_event(ApplicationEvent::Command(CommandId::PasteText(
            "$review preserve every marker".to_owned(),
        )))
        .expect("paste a skill-bearing prompt");
    let ApplicationTransition::AdmitPrompt { session, request } = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("submit skill-bearing prompt")
    else {
        panic!("Session prompt begins admission");
    };
    application
        .handle_event(ApplicationEvent::PromptAdmissionFailed {
            session,
            prompt_id: request.prompt.id,
            error: "catalog changed during admission".to_owned(),
        })
        .expect("reject admission atomically");
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("$review preserve every marker")
    );
    let ApplicationTransition::AdmitPrompt { request: retry, .. } = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("retry the restored prompt")
    else {
        panic!("restored prompt remains recoverable");
    };
    assert_eq!(retry.prompt.id, request.prompt.id);
    assert_eq!(retry.prompt.text, request.prompt.text);
    assert_eq!(retry.prompt.skill_invocations.len(), 1);
    assert_eq!(retry.prompt.skill_invocations[0].skill_id, review.id);
}

#[test]
fn skill_completion_shows_live_catalog_states_and_retries_failed_discovery() {
    let workspace = workspace_dir();
    let selection = AgentSelection {
        provider: ProviderId::new("codex"),
        model: ModelId::new("gpt-fixture"),
        options: Vec::new(),
    };
    let mut application = Application::new(workspace.path(), Default::default());
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(Uuid::new_v4(), 42).with_new_session_agent_selection(Some(selection)),
        )))
        .expect("connect application");
    let request = SkillCatalogRequest {
        provider: ProviderId::new("codex"),
        execution_directory: shaman::protocol::ExecutionDirectory {
            path: workspace.path().to_owned(),
        },
    };
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "$".to_owned(),
        )))
        .expect("type a skill marker while prefetch is pending");
    let loading = rendered_application_rows(&application).join("\n");
    assert!(loading.contains(" Skills "));
    assert!(loading.contains("Loading skills"));
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::ClearOrExit))
            .expect("clear the pending marker"),
        ApplicationTransition::Continue
    );

    let stale_skill = SkillDescriptor {
        id: SkillId::new("stale-review-id"),
        name: "review".to_owned(),
        description: "Review the current change".to_owned(),
        scope: Some("Workspace".to_owned()),
    };
    application
        .handle_event(ApplicationEvent::SkillsListed {
            request: request.clone(),
            catalog: SkillCatalog {
                provider: request.provider.clone(),
                execution_directory: request.execution_directory.clone(),
                skills: vec![stale_skill],
                capabilities: SkillCatalogCapabilities {
                    max_distinct_invocations: None,
                    supported_deliveries: vec![SkillPromptDelivery::Initial],
                },
                status: SkillCatalogStatus::Stale {
                    message: "refresh failed".to_owned(),
                },
            },
        })
        .expect("load stale skill catalog");
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::InsertText(
                "$".to_owned(),
            )))
            .expect("typing a skill marker retries stale discovery"),
        ApplicationTransition::RefreshSkills(request.clone())
    );
    let stale = rendered_application_rows(&application).join("\n");
    assert!(
        stale.contains("$review"),
        "stale entries remain presentational"
    );
    assert!(stale.contains("refresh failed"));
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(
                CommandId::ConfirmSelectedCompletion,
            ))
            .expect("stale row cannot be confirmed"),
        ApplicationTransition::Continue
    );
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::InsertText(
                "r".to_owned(),
            )))
            .expect("ordinary editing does not trigger another retry"),
        ApplicationTransition::Continue
    );

    application
        .handle_event(ApplicationEvent::SkillsListed {
            request: request.clone(),
            catalog: SkillCatalog {
                provider: request.provider,
                execution_directory: request.execution_directory,
                skills: vec![SkillDescriptor {
                    id: SkillId::new("fresh-review-id"),
                    name: "review".to_owned(),
                    description: "Review the current change".to_owned(),
                    scope: Some("Workspace".to_owned()),
                }],
                capabilities: SkillCatalogCapabilities {
                    max_distinct_invocations: None,
                    supported_deliveries: vec![SkillPromptDelivery::Initial],
                },
                status: SkillCatalogStatus::Fresh {
                    warning: Some("1 invalid skill was skipped".to_owned()),
                },
            },
        })
        .expect("load partial skill catalog");
    let partial = rendered_application_rows(&application).join("\n");
    assert!(partial.contains("$review"));
    assert!(partial.contains("1 invalid skill was skipped"));
}

#[test]
fn composer_text_keeps_a_column_of_air_inside_the_prompt_border() {
    let mut application = Application::default();
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "zebra".to_owned(),
        )))
        .expect("type a short prompt");
    let buffer = rendered_application_buffer(&application, 80, 30);
    let rows = buffer_rows(&buffer);
    let block = prompt_block(&rows);
    let typed = text_position(&buffer, "zebra");
    assert_eq!(
        typed.0,
        block.left + 2,
        "typed text starts a column inside the left border: {}",
        rows[block.top + 1]
    );
    assert_eq!(
        rendered_application_cursor_at(&application, 80, 30),
        Position::new(block.left + 7, typed.1),
        "the caret follows the text past the margin"
    );

    let mut filled = Application::default();
    filled
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "y".repeat(200),
        )))
        .expect("type a prompt wider than the composer");
    let filled_buffer = rendered_application_buffer(&filled, 80, 30);
    let filled_rows = buffer_rows(&filled_buffer);
    let first = text_position(&filled_buffer, "yyyy").1;
    let row = filled_rows[usize::from(first)].chars().collect::<Vec<_>>();
    assert_eq!(
        row[usize::from(block.right) - 1],
        ' ',
        "a filled row stops a column short of the right border: {}",
        filled_rows[usize::from(first)]
    );
    assert_eq!(
        row[usize::from(block.right) - 2],
        'y',
        "the margin is one column, not a wider gutter: {}",
        filled_rows[usize::from(first)]
    );
}

#[test]
fn composer_moves_whole_words_to_the_next_row_and_splits_only_oversized_ones() {
    let prompt = concat!(
        "Shaman wraps the composer by whole words so that no ordinary word ",
        "is ever cut across two rendered rows of the prompt block"
    );
    let mut application = Application::default();
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            prompt.to_owned(),
        )))
        .expect("type a prompt that outgrows one row");
    let buffer = rendered_application_buffer(&application, 80, 30);
    let rows = buffer_rows(&buffer);
    let block = prompt_block(&rows);
    let content = rows
        .iter()
        .skip(block.top + 1)
        .take_while(|row| !row.contains('└'))
        .map(|row| {
            row.chars()
                .skip(usize::from(block.left) + 1)
                .take(usize::from(block.right - block.left) - 1)
                .collect::<String>()
                .trim()
                .to_owned()
        })
        .collect::<Vec<_>>();
    assert!(
        content.len() > 1,
        "the prompt is long enough to wrap: {content:?}"
    );
    for word in prompt.split_whitespace() {
        assert!(
            content
                .iter()
                .any(|row| row.split_whitespace().any(|rendered| rendered == word)),
            "the word {word:?} stays whole on one row: {content:?}"
        );
    }

    let mut oversized = Application::default();
    let word = "z".repeat(100);
    oversized
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(format!(
            "hello {word}"
        ))))
        .expect("type a word too wide for a row of its own");
    let oversized_buffer = rendered_application_buffer(&oversized, 80, 30);
    let oversized_rows = buffer_rows(&oversized_buffer);
    let block = prompt_block(&oversized_rows);
    assert!(
        oversized_rows[block.top + 1].contains("hello")
            && !oversized_rows[block.top + 1].contains('z'),
        "the oversized word moves off the row it does not fit: {}",
        oversized_rows[block.top + 1]
    );
    assert_eq!(
        oversized_rows[block.top + 2]
            .chars()
            .skip(usize::from(block.left) + 2)
            .take(block.content_width())
            .collect::<String>(),
        "z".repeat(block.content_width()),
        "a word with nowhere to move to is split within, filling the row"
    );
}

#[test]
fn composer_cursor_wraps_at_the_right_edge_and_remains_visible_when_scrolled() {
    let mut wrapped = Application::default();
    let empty = rendered_application_buffer(&wrapped, 80, 30);
    let content_width = prompt_block(&buffer_rows(&empty)).content_width();
    wrapped
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "x".repeat(content_width),
        )))
        .expect("fill the composer's content row");
    let wrapped_buffer = rendered_application_buffer(&wrapped, 80, 30);
    let first = text_position(&wrapped_buffer, "xxxx");
    assert_eq!(prompt_block_height(&buffer_rows(&wrapped_buffer)), 4);
    assert_eq!(
        rendered_application_cursor_at(&wrapped, 80, 30),
        Position::new(first.0, first.1 + 1),
        "an insertion point after a full row belongs at the start of the next row"
    );

    let mut scrolled = Application::default();
    scrolled
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            (1..=20)
                .map(|line| format!("line{line:02}"))
                .collect::<Vec<_>>()
                .join("\n"),
        )))
        .expect("type a prompt taller than the composer cap");
    let scrolled_buffer = rendered_application_buffer(&scrolled, 80, 30);
    let final_line = text_position(&scrolled_buffer, "line20");
    assert_eq!(
        rendered_application_cursor_at(&scrolled, 80, 30),
        Position::new(final_line.0 + 6, final_line.1)
    );
}

#[test]
fn semantic_bindings_preserve_multiline_unicode_input_and_clear_before_exit() {
    let mut application = Application::default();
    let paste = command_for_terminal_event(InputEvent::Paste("a🙂β".to_owned()))
        .expect("map bracketed paste to editor input");
    application
        .handle_event(ApplicationEvent::Command(paste))
        .expect("paste Unicode text");
    application
        .handle_event(ApplicationEvent::Command(
            command_for_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Left,
                KeyModifiers::NONE,
            )))
            .expect("map left cursor movement"),
        ))
        .expect("move over one Unicode character");
    application
        .handle_event(ApplicationEvent::Command(CommandId::DeleteBackward))
        .expect("delete the preceding Unicode character");

    for event in [
        InputEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
        InputEvent::Paste("x\ny".to_owned()),
    ] {
        application
            .handle_event(ApplicationEvent::Command(
                command_for_terminal_event(event).expect("map multiline editor input"),
            ))
            .expect("edit multiline prompt");
    }
    let screen = rendered_application_rows(&application).join("\n");
    assert!(screen.contains("a"));
    assert!(screen.contains("x"));
    assert!(screen.contains("yβ"));
    assert!(!screen.contains('🙂'));
    assert!(!screen.contains("Enter submit"));
    assert!(!screen.contains("Shift+Enter newline"));
    assert!(!screen.contains("Alt+Enter queue"));

    assert_eq!(
        command_for_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        ))),
        Some(CommandId::SubmitSteer)
    );
    assert_eq!(
        command_for_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::CONTROL,
        ))),
        Some(CommandId::InsertNewline)
    );
    assert_eq!(
        command_for_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('j'),
            KeyModifiers::CONTROL,
        ))),
        Some(CommandId::InsertNewline)
    );
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::ClearOrExit))
            .expect("clear non-empty composer"),
        ApplicationTransition::Continue
    );
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("Type a prompt")
    );
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::ClearOrExit))
            .expect("exit with an empty composer"),
        ApplicationTransition::Exit
    );
}

#[test]
fn composer_grows_to_one_third_of_the_terminal_then_scrolls_internally() {
    let mut one_line = Application::default();
    one_line
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "one line".to_owned(),
        )))
        .expect("type short prompt");
    let one_line_rows = rendered_application_rows_at(&one_line, 80, 30);
    assert_eq!(prompt_block_height(&one_line_rows), 3);

    let mut four_lines = Application::default();
    four_lines
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "one\ntwo\nthree\nfour".to_owned(),
        )))
        .expect("type multiline prompt");
    let four_line_rows = rendered_application_rows_at(&four_lines, 80, 30);
    assert_eq!(prompt_block_height(&four_line_rows), 6);

    let mut long = Application::default();
    long.handle_event(ApplicationEvent::Command(CommandId::InsertText(
        (1..=20)
            .map(|line| format!("line{line:02}"))
            .collect::<Vec<_>>()
            .join("\n"),
    )))
    .expect("type long prompt");
    let long_rows = rendered_application_rows_at(&long, 80, 30);
    let long_screen = long_rows.join("\n");
    assert_eq!(prompt_block_height(&long_rows), 12);
    assert!(long_screen.contains("line20"));
    assert!(!long_screen.contains("line01"));
}

#[test]
fn text_entered_while_the_first_session_is_created_becomes_its_draft() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "Initial Prompt".to_owned(),
        )))
        .expect("type initial Prompt");
    let ApplicationTransition::CreateSession(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("submit initial Prompt")
    else {
        panic!("landing submission should create a Session");
    };
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "next Prompt".to_owned(),
        )))
        .expect("begin the next Prompt while creation is pending");
    application
        .handle_event(ApplicationEvent::Command(CommandId::MoveCursorLeft))
        .expect("move the pending landing draft cursor");

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
            failed_session_snapshot(
                SessionId::new(),
                request.prompt.id,
                &request.prompt.text,
                workspace.path(),
            ),
        )))
        .expect("enter created Session");
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "!".to_owned(),
        )))
        .expect("edit the migrated Session draft at its preserved cursor");

    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("next Promp!t")
    );
}

/// The composer box at the bottom of the frame, read apart from the Transcript
/// above it.
fn composer_box_rows(application: &Application, width: u16, height: u16) -> Vec<String> {
    let rows = rendered_application_rows_at(application, width, height);
    let top = rows
        .iter()
        .rposition(|row| row.contains('┌') || row.contains('╭'))
        .unwrap_or(0);
    rows[top..].to_vec()
}

#[test]
fn multiline_history_is_boundary_aware_and_session_drafts_keep_their_cursor() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let (first_session, first_snapshot) = enter_session(&mut application, workspace.path());
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "top\nbottom".to_owned(),
        )))
        .expect("type multiline draft");
    let buffer = rendered_application_buffer(&application, 80, 24);
    let top = text_position(&buffer, "top");
    let bottom = text_position(&buffer, "bottom");

    // First Up moves from row 1 to row 0 without recalling history.
    application
        .handle_event(ApplicationEvent::Command(CommandId::HistoryPrevious))
        .expect("move within multiline draft before navigating history");
    assert_eq!(
        rendered_application_cursor_at(&application, 80, 24),
        Position::new(top.0 + 3, top.1)
    );
    assert!(
        composer_box_rows(&application, 80, 24)
            .join("\n")
            .contains("bottom")
    );

    // Second Up on the first row moves the caret to the very start, still
    // keeping the draft in place.
    application
        .handle_event(ApplicationEvent::Command(CommandId::HistoryPrevious))
        .expect("move caret to the draft's very start before recalling history");
    assert_eq!(
        rendered_application_cursor_at(&application, 80, 24),
        Position::new(top.0, top.1)
    );
    assert!(
        composer_box_rows(&application, 80, 24)
            .join("\n")
            .contains("bottom")
    );

    // Third Up at the very start recalls history, placing the caret at start.
    application
        .handle_event(ApplicationEvent::Command(CommandId::HistoryPrevious))
        .expect("navigate history at the draft's very start");
    let recalled_rows = composer_box_rows(&application, 80, 24).join("\n");
    assert!(recalled_rows.contains("Initial prompt"), "{recalled_rows}");
    assert!(!recalled_rows.contains("bottom"), "{recalled_rows}");
    let recalled_buffer = rendered_application_buffer(&application, 80, 24);
    let recalled_start = Position::new(
        top.0,
        rendered_application_cursor_at(&application, 80, 24).y,
    );
    let recalled_slice: String = (recalled_start.x..recalled_start.x + 14)
        .map(|x| recalled_buffer[(x, recalled_start.y)].symbol())
        .collect();
    assert_eq!(recalled_slice, "Initial prompt");
    assert_eq!(
        rendered_application_cursor_at(&application, 80, 24),
        recalled_start,
        "recalling backwards lands the caret at the recalled prompt's start"
    );

    // First Down from the recalled prompt's start moves the caret to its end.
    application
        .handle_event(ApplicationEvent::Command(CommandId::HistoryNext))
        .expect("move caret to the recalled prompt's end");
    assert_eq!(
        rendered_application_cursor_at(&application, 80, 24),
        Position::new(recalled_start.x + 14, recalled_start.y)
    );
    assert!(
        composer_box_rows(&application, 80, 24)
            .join("\n")
            .contains("Initial prompt")
    );

    // Second Down at the very end restores the multiline draft intact.
    application
        .handle_event(ApplicationEvent::Command(CommandId::HistoryNext))
        .expect("restore multiline draft from history navigation");
    let restored_rows = composer_box_rows(&application, 80, 24).join("\n");
    assert!(restored_rows.contains("top"), "{restored_rows}");
    assert!(restored_rows.contains("bottom"), "{restored_rows}");
    assert_eq!(
        rendered_application_cursor_at(&application, 80, 24),
        Position::new(bottom.0 + 6, bottom.1)
    );

    application
        .handle_event(ApplicationEvent::Command(CommandId::ClearOrExit))
        .expect("clear first session draft");
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "ac".to_owned(),
        )))
        .expect("type first session draft");
    application
        .handle_event(ApplicationEvent::Command(CommandId::MoveCursorLeft))
        .expect("place first session cursor between characters");

    let second_session = SessionId::new();
    let second_snapshot = failed_session_snapshot(
        second_session,
        PromptId::new(),
        "Second session prompt",
        workspace.path(),
    );
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
            second_snapshot,
        )))
        .expect("switch to second session");
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "second draft".to_owned(),
        )))
        .expect("type second session draft");

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
            first_snapshot,
        )))
        .expect("switch back to first session");
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "b".to_owned(),
        )))
        .expect("insert at restored first session cursor");
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("abc")
    );

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
            failed_session_snapshot(
                second_session,
                PromptId::new(),
                "Second session prompt",
                workspace.path(),
            ),
        )))
        .expect("return to second session");
    let second_screen = rendered_application_rows(&application).join("\n");
    assert!(second_screen.contains("second draft"));
    assert!(!second_screen.contains("abc"));
    assert_ne!(first_session, second_session);
}

#[test]
fn vertical_navigation_follows_painted_rows_and_preserves_display_column() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    application
        .handle_terminal_event(InputEvent::Paste(
            "abcdefghijklmnopqrstuvwxyz\nABCDEFGHIJKLMNOPQRSTU".into(),
        ))
        .unwrap();

    // At 28 terminal columns the Landing composer has 22 text columns, so the
    // first written Line occupies a full Row followed by a four-column Row.
    let buffer = rendered_application_buffer(&application, 28, 30);
    let first = text_position(&buffer, "abcdefghijklmnopqrstuv");
    let short = text_position(&buffer, "wxyz");
    let last = text_position(&buffer, "ABCDEFGHIJKLMNOPQRSTU");
    assert_eq!(
        rendered_application_cursor_at(&application, 28, 30),
        Position::new(last.0 + 21, last.1)
    );

    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(
        rendered_application_cursor_at(&application, 28, 30),
        Position::new(short.0 + 4, short.1),
        "a short row clamps the caret to its end"
    );
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(
        rendered_application_cursor_at(&application, 28, 30),
        Position::new(first.0 + 21, first.1),
        "the original display column survives the short row"
    );
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(
        rendered_application_cursor_at(&application, 28, 30),
        Position::new(last.0 + 21, last.1)
    );

    composer_selection_key(&mut application, KeyCode::Left, KeyModifiers::NONE);
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(
        rendered_application_cursor_at(&application, 28, 30),
        Position::new(first.0 + 20, first.1),
        "horizontal movement establishes a new preferred display column"
    );
}

#[test]
fn shift_vertical_navigation_selects_painted_rows_without_history() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    application
        .handle_terminal_event(InputEvent::Paste(
            "abcdefghijklmnopqrstuvwxyz\nABCDEFGHIJKLMNOPQRSTU".into(),
        ))
        .unwrap();
    rendered_application_buffer(&application, 28, 30);

    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::SHIFT);
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::SHIFT);
    assert_eq!(
        composer_selection_key(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard("vwxyz\nABCDEFGHIJKLMNOPQRSTU".into())
    );
}

#[test]
fn vertical_navigation_uses_valid_wide_character_boundaries() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    application.handle_event(write_draft("a\n界x\nb")).unwrap();
    let buffer = rendered_application_buffer(&application, 28, 30);
    // Ratatui reserves a continuation cell after the two-column character,
    // so locate the character itself rather than requiring `x` to be adjacent
    // in the buffer's cell-symbol String.
    let wide = text_position(&buffer, "界");
    let last = text_position(&buffer, "b");

    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(
        rendered_application_cursor_at(&application, 28, 30),
        Position::new(wide.0, wide.1),
        "column one is equally close to either side of the wide character and chooses its start"
    );
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(
        rendered_application_cursor_at(&application, 28, 30),
        Position::new(last.0 + 1, last.1)
    );
}

#[test]
fn vertical_navigation_accounts_for_an_exact_width_trailing_caret_row() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    type_terminal_text(&mut application, "abcdefghijklmnopqrstuv");
    let buffer = rendered_application_buffer(&application, 28, 30);
    let text = text_position(&buffer, "abcdefghijklmnopqrstuv");
    let trailing = rendered_application_cursor_at(&application, 28, 30);
    assert_eq!(trailing, Position::new(text.0, text.1 + 1));

    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(
        rendered_application_cursor_at(&application, 28, 30),
        Position::new(text.0, text.1)
    );
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(
        rendered_application_cursor_at(&application, 28, 30),
        trailing
    );
}

#[test]
fn history_waits_until_the_caret_reaches_the_draft_ends() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    enter_session(&mut application, workspace.path());
    type_terminal_text(&mut application, "abcdefghijklmnopqrstuvwxyz");
    let buffer = rendered_application_buffer(&application, 28, 30);
    let first = text_position(&buffer, "abcdefghijklmnopqrstuv");
    let second = text_position(&buffer, "wxyz");

    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(
        rendered_application_cursor_at(&application, 28, 30),
        Position::new(first.0 + 4, first.1),
        "Up traverses the wrapped draft before browsing history"
    );
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(
        rendered_application_cursor_at(&application, 28, 30),
        Position::new(first.0, first.1),
        "Up on the first painted row short of the start moves the caret to the start"
    );
    assert!(
        composer_box_rows(&application, 28, 30)
            .join("\n")
            .contains("abcdefghijklmnopqrstuv"),
        "the wrapped draft stays put until a second Up at the very start"
    );
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    assert!(
        composer_box_rows(&application, 28, 30)
            .join("\n")
            .contains("Initial prompt"),
        "Up at the very start recalls history"
    );
    let recalled_cursor = rendered_application_cursor_at(&application, 28, 30);
    assert_eq!(
        recalled_cursor.x, first.0,
        "recalling backwards places the caret at the recalled prompt's start"
    );

    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(
        rendered_application_cursor_at(&application, 28, 30),
        Position::new(first.0 + 14, recalled_cursor.y),
        "Down on the last painted row short of the end moves the caret to the end"
    );
    assert!(
        composer_box_rows(&application, 28, 30)
            .join("\n")
            .contains("Initial prompt"),
        "history stays on the recalled prompt until a second Down at the very end"
    );
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    let restored = composer_box_rows(&application, 28, 30).join("\n");
    assert!(
        restored.contains("abcdefghijklmnopqrstuv") && restored.contains("wxyz"),
        "Down at the very end restores the wrapped scratch draft: {restored}"
    );
    assert_eq!(
        rendered_application_cursor_at(&application, 28, 30),
        Position::new(second.0 + 4, second.1)
    );
}

#[test]
fn prompt_history_walks_multi_entry_and_multiline_history_without_losing_a_draft() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let (session_id, mut snapshot) = enter_session(&mut application, workspace.path());

    // Submit a second, multi-line prompt so history holds two entries:
    // ["Initial prompt", "second top\nsecond bottom"].
    application
        .handle_event(write_draft("second top\nsecond bottom"))
        .expect("write second prompt");
    let ApplicationTransition::AdmitPrompt { request, .. } = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("submit second prompt")
    else {
        panic!("second prompt is admitted");
    };
    let mut revision = snapshot.revision;
    revision = SessionRevision(revision.0 + 1);
    snapshot.revision = revision;
    snapshot.prompts.push(shaman::protocol::Prompt {
        id: request.prompt.id,
        text: request.prompt.text.clone(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: request.delivery,
        admission_order: shaman::protocol::PromptOrder(2),
        status: shaman::protocol::PromptStatus::Delivered,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    });
    application
        .handle_event(ApplicationEvent::PromptAdmissionSucceeded {
            session: shaman::protocol::SessionReference::new(
                shaman::protocol::Origin::Local,
                session_id,
            ),
            prompt_id: request.prompt.id,
        })
        .expect("admit second prompt");
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(snapshot)))
        .expect("deliver second prompt");

    // Empty draft: caret is already at the very start, so a single Up recalls.
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    let box_text = composer_box_rows(&application, 80, 24).join("\n");
    assert!(
        box_text.contains("second top") && box_text.contains("second bottom"),
        "Up on empty draft recalls latest history entry immediately: {box_text}"
    );
    // Caret sits at offset 0 of the multi-line recalled prompt, so another Up
    // immediately recalls the earlier entry in a single press.
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    let box_text = composer_box_rows(&application, 80, 24).join("\n");
    assert!(
        box_text.contains("Initial prompt") && !box_text.contains("second top"),
        "repeated Up walks through multiline history one press per entry: {box_text}"
    );

    // Return to empty draft: first Down to end of "Initial prompt", second
    // Down to "second top\nsecond bottom" (caret at end), third Down to empty.
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert!(
        composer_box_rows(&application, 80, 24)
            .join("\n")
            .contains("Initial prompt")
    );
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    let box_text = composer_box_rows(&application, 80, 24).join("\n");
    assert!(
        box_text.contains("second top") && box_text.contains("second bottom"),
        "Down at very end recalls next history entry: {box_text}"
    );
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    let box_text = composer_box_rows(&application, 80, 24).join("\n");
    assert!(
        !box_text.contains("second top") && !box_text.contains("Initial prompt"),
        "repeated Down walks forward one press per entry even across multiline entries: {box_text}"
    );

    // Now write an unsent draft, walk all the way past the oldest entry, and
    // walk back down — the draft must survive untouched.
    type_terminal_text(&mut application, "unsent draft");
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    assert!(
        composer_box_rows(&application, 80, 24)
            .join("\n")
            .contains("unsent draft"),
        "first Up moves caret to start without overwriting the draft"
    );
    // Recall "second top\nsecond bottom", then "Initial prompt", then press Up
    // again at the oldest entry.
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    assert!(
        composer_box_rows(&application, 80, 24)
            .join("\n")
            .contains("Initial prompt")
    );

    // Move to end of "Initial prompt", step forward to "second top\nsecond
    // bottom" (caret at end), then step forward to restore "unsent draft".
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert!(
        composer_box_rows(&application, 80, 24)
            .join("\n")
            .contains("unsent draft"),
        "walking through history and back never loses the draft"
    );

    // Also verify navigating downward through a multi-line recalled prompt:
    // Up twice recalls "second top\nsecond bottom" with caret at start (0).
    // First Down moves to row 1 col 0; second Down moves to row 1 end; third
    // Down restores "unsent draft".
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    assert!(
        composer_box_rows(&application, 80, 24)
            .join("\n")
            .contains("second bottom")
    );
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert!(
        composer_box_rows(&application, 80, 24)
            .join("\n")
            .contains("second bottom"),
        "first Down moves from first row to second row of recalled multiline prompt"
    );
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert!(
        composer_box_rows(&application, 80, 24)
            .join("\n")
            .contains("second bottom"),
        "second Down moves from start of last row to its end"
    );
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert!(
        composer_box_rows(&application, 80, 24)
            .join("\n")
            .contains("unsent draft"),
        "third Down at the very end restores the unsent draft"
    );
}

#[test]
fn up_and_down_with_active_selection_at_draft_ends_clear_selection_without_recalling() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    enter_session(&mut application, workspace.path());
    type_terminal_text(&mut application, "current");

    // Reverse-select the whole draft so focus sits at offset 0.
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::SHIFT);
    assert_composer_mark(&application, 80, "current", true);

    // Up with an active selection clears it without recalling history.
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    assert_composer_mark(&application, 80, "current", false);
    assert!(
        composer_box_rows(&application, 80, 24)
            .join("\n")
            .contains("current"),
        "Up with an active selection at offset 0 clears selection without recalling"
    );

    // Next Up (now collapsed at offset 0) recalls "Initial prompt".
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    assert!(
        composer_box_rows(&application, 80, 24)
            .join("\n")
            .contains("Initial prompt")
    );

    // Select all so focus sits at the very end of "Initial prompt".
    composer_selection_key(&mut application, KeyCode::Char('a'), KeyModifiers::CONTROL);
    let cursor = rendered_application_cursor_at(&application, 80, 24);
    let buffer = rendered_application_buffer(&application, 80, 24);
    assert!(
        buffer[(cursor.x - 1, cursor.y)]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED),
        "Ctrl+A selects the recalled prompt in the composer"
    );

    // Down with an active selection at the end clears it without stepping
    // forward in history.
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    let buffer = rendered_application_buffer(&application, 80, 24);
    assert!(
        !buffer[(cursor.x - 1, cursor.y)]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED),
        "Down clears the composer selection"
    );
    assert!(
        composer_box_rows(&application, 80, 24)
            .join("\n")
            .contains("Initial prompt"),
        "Down with an active selection at the end clears selection without recalling"
    );

    // Next Down (now collapsed at the end) restores "current".
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert!(
        composer_box_rows(&application, 80, 24)
            .join("\n")
            .contains("current")
    );
}

/// Where the composer's Prompt block sits on screen.
struct PromptBlock {
    left: u16,
    right: u16,
    top: usize,
}

impl PromptBlock {
    /// The columns the Prompt's text is laid out over: the block, less its two
    /// borders and the column of air kept inside each.
    fn content_width(&self) -> usize {
        usize::from(self.right - self.left) - 3
    }
}

fn prompt_block(rows: &[String]) -> PromptBlock {
    let top = rows
        .iter()
        .position(|row| row.contains('┌'))
        .expect("Prompt block top border is rendered");
    let left = rows[top]
        .chars()
        .position(|character| character == '┌')
        .expect("Prompt block has a left border") as u16;
    let right = rows[top]
        .chars()
        .position(|character| character == '┐')
        .expect("Prompt block has a right border") as u16;
    PromptBlock { left, right, top }
}

fn prompt_block_height(rows: &[String]) -> usize {
    let top = prompt_block(rows).top;
    let bottom = rows
        .iter()
        .enumerate()
        .skip(top + 1)
        .find_map(|(index, row)| row.contains('└').then_some(index))
        .expect("Prompt block bottom border is rendered");
    bottom - top + 1
}

/// Writes `text` into the composer as typing it would, lines and all: a
/// paste of that many lines would stand in the draft as a Collapsed Paste.
fn write_draft(text: &str) -> ApplicationEvent {
    ApplicationEvent::Command(CommandId::InsertText(text.to_owned()))
}

pub(crate) fn application_with_skills(
    skills: Vec<SkillDescriptor>,
    max_distinct_invocations: Option<u32>,
) -> (WorkspaceDir, Application) {
    let workspace = workspace_dir();
    let selection = AgentSelection {
        provider: ProviderId::new("codex"),
        model: ModelId::new("gpt-fixture"),
        options: Vec::new(),
    };
    let mut application = Application::new(workspace.path(), Default::default());
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(Uuid::new_v4(), 42).with_new_session_agent_selection(Some(selection)),
        )))
        .expect("connect application");
    let request = SkillCatalogRequest {
        provider: ProviderId::new("codex"),
        execution_directory: shaman::protocol::ExecutionDirectory {
            path: workspace.path().to_owned(),
        },
    };
    application
        .handle_event(ApplicationEvent::SkillsListed {
            request: request.clone(),
            catalog: SkillCatalog {
                provider: request.provider,
                execution_directory: request.execution_directory,
                skills,
                capabilities: SkillCatalogCapabilities {
                    max_distinct_invocations,
                    supported_deliveries: vec![SkillPromptDelivery::Initial],
                },
                status: SkillCatalogStatus::Fresh { warning: None },
            },
        })
        .expect("load skill catalog");
    (workspace, application)
}

#[test]
fn clicking_the_composer_places_the_insertion_point_on_landing_and_session() {
    for session in [false, true] {
        let workspace = workspace_dir();
        let mut application = connected_application(workspace.path());
        if session {
            enter_session(&mut application, workspace.path());
        }
        type_terminal_text(&mut application, "hello world");
        let buffer = rendered_application_buffer(&application, 100, 30);
        let (x, y) = text_position(&buffer, "hello world");
        click_composer(&mut application, x + 6, y);
        type_terminal_text(&mut application, "beautiful ");
        assert!(
            rendered_application_rows_at(&application, 100, 30)
                .join("\n")
                .contains("hello beautiful world")
        );
    }
}

fn click_composer(application: &mut Application, column: u16, row: u16) {
    super::support::click_mouse(
        application,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        },
    )
    .expect("click the composer");
}

#[test]
fn composer_clicks_resolve_unicode_and_blank_cells_to_insertion_boundaries() {
    for (text, dx, dy, expected) in [
        ("a🙂β", 1, 0, "a!🙂β"),
        ("a🙂β", 2, 0, "a!🙂β"),
        ("a🙂β", 3, 0, "a🙂!β"),
        ("ae\u{301}z", 2, 0, "ae\u{301}!z"),
        ("first\nsecond", 3, 1, "first\nsec!ond"),
        ("first\nsecond", 12, 0, "first!\nsecond"),
        ("first\n\nlast", 12, 1, "first\n!\nlast"),
        ("", 12, 0, "!"),
    ] {
        let workspace = workspace_dir();
        let mut application = connected_application(workspace.path());
        application.handle_event(write_draft(text)).unwrap();
        let buffer = rendered_application_buffer(&application, 80, 30);
        let block = prompt_block(&buffer_rows(&buffer));
        click_composer(
            &mut application,
            block.left + 2 + dx,
            block.top as u16 + 1 + dy,
        );
        type_terminal_text(&mut application, "!");
        let ApplicationTransition::CreateSession(request) = application
            .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
            .expect("submit the edited prompt")
        else {
            panic!("the edited prompt should begin a session");
        };
        assert_eq!(request.prompt.text, expected, "click in {text:?}");
    }
}

#[test]
fn control_characters_in_a_draft_never_reach_a_screen_cell() {
    let mut application = Application::default();
    application
        .handle_terminal_event(InputEvent::Paste(
            "alpha\rbravo\tcharlie\x07delta".to_owned(),
        ))
        .unwrap();

    let buffer = rendered_application_buffer(&application, 80, 30);

    // A cell's symbol goes to the terminal as it is, so a carriage return in one
    // would send the text after it to the left edge, out of the composer.
    assert!(
        !buffer
            .content()
            .iter()
            .any(|cell| cell.symbol().contains(char::is_control)),
        "no cell draws a control character"
    );
    let block = prompt_block(&buffer_rows(&buffer));
    let (x, y) = text_position(&buffer, "alphabravo charliedelta");
    assert!(
        usize::from(y) > block.top,
        "the text stands in the composer"
    );

    // The tab draws as one column, and a click past it lands where it is drawn.
    let charlie = x + u16::try_from("alphabravo ".len()).unwrap();
    click_composer(&mut application, charlie + 3, y);
    type_terminal_text(&mut application, "!");
    assert!(
        rendered_application_rows_at(&application, 80, 30)
            .join("\n")
            .contains("alphabravo cha!rliedelta")
    );
}

#[test]
fn composer_clicks_follow_word_wrapping_and_internal_scrolling_after_resize() {
    let mut application = Application::default();
    application
        .handle_terminal_event(InputEvent::Paste(
            "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo".to_owned(),
        ))
        .unwrap();
    rendered_application_buffer(&application, 100, 30);
    let buffer = rendered_application_buffer(&application, 40, 30);
    let (x, y) = text_position(&buffer, "foxtrot");
    let block = prompt_block(&buffer_rows(&buffer));
    assert!(
        usize::from(y) > block.top + 1,
        "the clicked word has wrapped"
    );
    click_composer(&mut application, x + 3, y);
    type_terminal_text(&mut application, "!");
    assert!(
        rendered_application_rows_at(&application, 40, 30)
            .join("\n")
            .contains("fox!trot")
    );

    let mut scrolled = Application::default();
    scrolled
        .handle_event(write_draft(
            &(1..=20)
                .map(|line| format!("line{line:02}"))
                .collect::<Vec<_>>()
                .join("\n"),
        ))
        .unwrap();
    let buffer = rendered_application_buffer(&scrolled, 80, 30);
    assert!(!buffer_rows(&buffer).join("\n").contains("line01"));
    let (x, y) = text_position(&buffer, "line15");
    click_composer(&mut scrolled, x + 4, y);
    type_terminal_text(&mut scrolled, "!");
    assert!(
        rendered_application_rows_at(&scrolled, 80, 30)
            .join("\n")
            .contains("line!15")
    );
}

#[test]
fn composer_clicks_ignore_borders_padding_and_unpaired_mouse_events() {
    for target in 0..7 {
        let mut application = Application::default();
        type_terminal_text(&mut application, "hello");
        let buffer = rendered_application_buffer(&application, 80, 30);
        let block = prompt_block(&buffer_rows(&buffer));
        let row = block.top as u16 + 1;
        let (column, row, kind) = match target {
            0 => (block.left, row, MouseEventKind::Down(MouseButton::Left)),
            1 => (block.left + 1, row, MouseEventKind::Down(MouseButton::Left)),
            2 => (
                block.right - 1,
                row,
                MouseEventKind::Down(MouseButton::Left),
            ),
            3 => (
                block.left + 2,
                row - 1,
                MouseEventKind::Down(MouseButton::Left),
            ),
            4 => (block.left + 2, row, MouseEventKind::Up(MouseButton::Left)),
            5 => (block.left + 2, row, MouseEventKind::Drag(MouseButton::Left)),
            _ => (0, row, MouseEventKind::Down(MouseButton::Left)),
        };
        super::support::click_mouse(
            &mut application,
            MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            },
        )
        .unwrap();
        type_terminal_text(&mut application, "!");
        assert!(
            rendered_application_rows_at(&application, 80, 30)
                .join("\n")
                .contains("hello!")
        );
    }
}

#[test]
fn clicking_the_composer_takes_keyboard_focus_back_from_the_sidebar() {
    let mut application = Application::default();
    type_terminal_text(&mut application, "hello world");
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('b'),
            KeyModifiers::CONTROL,
        )))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 120, 30);
    let (x, y) = text_position(&buffer, "hello world");
    click_composer(&mut application, x + 6, y);
    type_terminal_text(&mut application, "beautiful ");
    assert!(
        rendered_application_rows_at(&application, 120, 30)
            .join("\n")
            .contains("hello beautiful world")
    );
}

#[test]
fn a_frame_without_a_composer_forgets_the_old_click_target() {
    let mut application = Application::default();
    type_terminal_text(&mut application, "hello");
    let buffer = rendered_application_buffer(&application, 80, 30);
    let (x, y) = text_position(&buffer, "hello");
    rendered_application_buffer(&application, 20, 4);
    click_composer(&mut application, x, y);
    type_terminal_text(&mut application, "!");
    assert!(
        rendered_application_rows_at(&application, 80, 30)
            .join("\n")
            .contains("hello!")
    );
}

#[test]
fn clicking_blank_space_after_a_wrapped_row_keeps_the_cursor_on_that_row() {
    let mut application = Application::default();
    application
        .handle_terminal_event(InputEvent::Paste(format!("hello {}", "z".repeat(100))))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 80, 30);
    let (x, y) = text_position(&buffer, "hello");
    click_composer(&mut application, x + 10, y);
    assert_eq!(
        rendered_application_cursor_at(&application, 80, 30),
        Position::new(x + 6, y)
    );
    application
        .handle_event(ApplicationEvent::Command(CommandId::MoveCursorLeft))
        .unwrap();
    assert_eq!(
        rendered_application_cursor_at(&application, 80, 30),
        Position::new(x + 5, y)
    );
    type_terminal_text(&mut application, "!");
    assert!(
        rendered_application_rows_at(&application, 80, 30)
            .join("\n")
            .contains("hello!")
    );
}

#[test]
fn clicking_blank_space_after_a_wide_hard_wrap_preserves_the_insertion_offset() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let empty = rendered_application_buffer(&application, 80, 30);
    let width = prompt_block(&buffer_rows(&empty)).content_width();
    // An oversized word whose first row leaves one cell before the next emoji.
    let prefix = "a".repeat(width - 3);
    let text = format!("{prefix}🙂🙂🙂");
    application
        .handle_terminal_event(InputEvent::Paste(text))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 80, 30);
    let block = prompt_block(&buffer_rows(&buffer));
    let x = block.left + 2 + width as u16 - 1;
    let y = block.top as u16 + 1;
    click_composer(&mut application, x, y);
    assert_eq!(
        rendered_application_cursor_at(&application, 80, 30),
        Position::new(x, y)
    );
    type_terminal_text(&mut application, "!");
    let ApplicationTransition::CreateSession(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .unwrap()
    else {
        panic!("submit the edited prompt");
    };
    assert_eq!(request.prompt.text, format!("{prefix}🙂!🙂🙂"));
}

#[test]
fn composer_selection_highlights_typed_text_and_not_the_padding_past_it() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let draft = "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima";
    type_terminal_text(&mut application, draft);
    let buffer = rendered_application_buffer(&application, 50, 24);
    let start = text_position(&buffer, "alpha");
    let end = text_position(&buffer, "lima");
    assert!(end.1 > start.1);
    // The drag runs well past the end of the typed text on both rows.
    for (kind, position) in [
        (MouseEventKind::Down(MouseButton::Left), start),
        (MouseEventKind::Drag(MouseButton::Left), (end.0 + 12, end.1)),
    ] {
        application
            .handle_terminal_event(InputEvent::Mouse(MouseEvent {
                kind,
                column: position.0,
                row: position.1,
                modifiers: KeyModifiers::NONE,
            }))
            .unwrap();
    }
    let selected = rendered_application_buffer(&application, 50, 24);
    let reversed = |position: (u16, u16)| {
        selected[position]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED)
    };
    assert!(reversed(start));
    assert!(reversed(end));
    assert!(reversed((end.0 + "lima".len() as u16 - 1, end.1)));
    for y in start.1..=end.1 {
        // The interior runs from the text's first column to the right border.
        let border = (start.0..50)
            .find(|x| buffer[(*x, y)].symbol() == "│")
            .expect("the composer draws a right border");
        let last_text = (start.0..border)
            .rev()
            .find(|x| !buffer[(*x, y)].symbol().trim().is_empty())
            .expect("each selected row holds typed text");
        assert!(last_text + 1 < border, "row {y} has no padding to check");
        // Each wrapped row retains the draft's single word-separating space.
        // Only the cells after that character are layout padding.
        let padding_start = last_text + if y < end.1 { 2 } else { 1 };
        if y < end.1 {
            assert!(reversed((last_text + 1, y)));
        }
        for x in padding_start..border {
            assert!(!reversed((x, y)), "padding lit at {x},{y}");
        }
    }
}

#[test]
fn composer_selection_copies_unwrapped_text_on_release_then_replaces_the_draft() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let mut settings = shaman::protocol::EffectiveSettings::default();
    settings.text_selection.copy = shaman::protocol::TextSelectionCopy::Release;
    crate::tui_rendering::support::deliver_settings(&mut application, settings);
    let draft = "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima";
    type_terminal_text(&mut application, draft);
    let buffer = rendered_application_buffer(&application, 50, 24);
    let start = text_position(&buffer, "alpha");
    let end = text_position(&buffer, "lima");
    assert!(end.1 > start.1);
    let cursor = rendered_application_cursor_at(&application, 50, 24);
    for (kind, position) in [
        (MouseEventKind::Down(MouseButton::Left), start),
        (MouseEventKind::Drag(MouseButton::Left), (end.0 + 3, end.1)),
    ] {
        application
            .handle_terminal_event(InputEvent::Mouse(MouseEvent {
                kind,
                column: position.0,
                row: position.1,
                modifiers: KeyModifiers::NONE,
            }))
            .unwrap();
    }
    let selected = rendered_application_buffer(&application, 50, 24);
    assert!(
        selected[start]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED)
    );
    let copied = application
        .handle_terminal_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: end.0 + 3,
            row: end.1,
            modifiers: KeyModifiers::NONE,
        }))
        .unwrap();
    assert!(
        matches!(copied, ApplicationTransition::CopyToClipboard(ref text) if text.text == draft),
        "{copied:?}"
    );
    assert_eq!(rendered_application_cursor_at(&application, 50, 24), cursor);
    type_terminal_text(&mut application, "!");
    assert!(
        !rendered_application_buffer(&application, 50, 24)[start]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED)
    );
    let ApplicationTransition::CreateSession(request) = application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )))
        .unwrap()
    else {
        panic!("submit the replacement");
    };
    assert_eq!(request.prompt.text, "!");
}

#[test]
fn composer_line_edges_resolve_through_application_and_stay_on_the_written_line() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let draft = "first\na🙂β middle wraps across rows\nlast";
    application
        .handle_event(write_draft(draft))
        .expect("write a multiline draft");
    for _ in 0..8 {
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Left,
                KeyModifiers::NONE,
            )))
            .expect("move into the middle line");
    }

    for (code, modifiers, command) in [
        (
            KeyCode::Home,
            KeyModifiers::NONE,
            Some(CommandId::MoveCursorLineStart),
        ),
        (
            KeyCode::End,
            KeyModifiers::NONE,
            Some(CommandId::MoveCursorLineEnd),
        ),
        (
            KeyCode::End,
            KeyModifiers::CONTROL,
            Some(CommandId::FollowLatest),
        ),
        (KeyCode::Home, KeyModifiers::CONTROL, None),
    ] {
        assert_eq!(
            application.command_for_terminal_input(InputEvent::Key(KeyEvent::new(code, modifiers))),
            command,
        );
    }
    let buffer = rendered_application_buffer(&application, 80, 30);
    let middle = text_position(&buffer, "a🙂");
    for (code, column) in [(KeyCode::Home, 0), (KeyCode::End, 29), (KeyCode::Home, 0)] {
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)))
            .expect("move to the written line edge");
        assert_eq!(
            rendered_application_cursor_at(&application, 80, 30),
            Position::new(middle.0 + column, middle.1),
        );
        assert_eq!(rendered_application_buffer(&application, 80, 30), buffer);
    }
    // A narrow terminal wraps the Line; its edges still mean the written Line.
    let narrow = rendered_application_buffer(&application, 28, 30);
    let start = text_position(&narrow, "a🙂");
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::End,
            KeyModifiers::NONE,
        )))
        .expect("move past the wrapped row");
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Home,
            KeyModifiers::NONE,
        )))
        .expect("return to the written line start");
    assert_eq!(
        rendered_application_cursor_at(&application, 28, 30),
        Position::new(start.0, start.1)
    );

    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('b'),
            KeyModifiers::CONTROL,
        )))
        .expect("give the sidebar the keys");
    for code in [KeyCode::Home, KeyCode::End] {
        assert_eq!(
            application.command_for_terminal_input(InputEvent::Key(KeyEvent::new(
                code,
                KeyModifiers::NONE
            ))),
            None
        );
    }
}

fn composer_selection_key(
    application: &mut Application,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> ApplicationTransition {
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(code, modifiers)))
        .unwrap()
}

fn assert_composer_mark(application: &Application, width: u16, text: &str, selected: bool) {
    let buffer = rendered_application_buffer(application, width, 32);
    let position = text_position(&buffer, text);
    for x in position.0..position.0 + text.len() as u16 {
        assert_eq!(
            buffer[(x, position.1)]
                .modifier
                .contains(ratatui::style::Modifier::REVERSED),
            selected,
            "{text} at {x},{}",
            position.1
        );
    }
}

#[test]
fn composer_selection_survives_resize_and_copies_the_same_wrapped_text() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let mut settings = shaman::protocol::EffectiveSettings::default();
    settings.text_selection.copy = shaman::protocol::TextSelectionCopy::Release;
    crate::tui_rendering::support::deliver_settings(&mut application, settings);
    type_terminal_text(
        &mut application,
        "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima",
    );
    let buffer = rendered_application_buffer(&application, 50, 32);
    let start = text_position(&buffer, "bravo");
    let end = text_position(&buffer, "juliet");
    assert!(end.1 > start.1);
    let expected = ApplicationTransition::CopyToClipboard(
        "bravo charlie delta echo foxtrot golf hotel india juliet".into(),
    );
    assert_eq!(
        super::selection::drag(&mut application, start, (end.0 + 5, end.1)),
        expected
    );
    application
        .handle_terminal_event(InputEvent::Resize(80, 32))
        .unwrap();
    assert_composer_mark(&application, 80, "bravo", true);
    assert_composer_mark(&application, 80, "juliet", true);
    assert_composer_mark(&application, 80, "alpha", false);
    assert_eq!(
        composer_selection_key(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
        expected
    );
    assert_composer_mark(&application, 80, "bravo", false);
}

#[test]
fn composer_selection_survives_sidebar_and_picker_key_ownership() {
    use shaman::tui::SemanticCommandId;
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let mut settings = shaman::protocol::EffectiveSettings::default();
    settings.sidebar.initial_visibility = shaman::protocol::SidebarVisibility::Hidden;
    crate::tui_rendering::support::deliver_settings(&mut application, settings);
    type_terminal_text(&mut application, "marked draft");
    let buffer = rendered_application_buffer(&application, 140, 32);
    let start = text_position(&buffer, "marked draft");
    super::selection::drag(&mut application, start, (start.0 + 5, start.1));
    composer_selection_key(&mut application, KeyCode::Char('b'), KeyModifiers::CONTROL);
    assert_composer_mark(&application, 140, "marked", true);
    type_terminal_text(&mut application, "search");
    assert_composer_mark(&application, 140, "marked", true);
    composer_selection_key(&mut application, KeyCode::Char('b'), KeyModifiers::CONTROL);
    assert_composer_mark(&application, 140, "marked", true);
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::ThemeList,
        )))
        .unwrap();
    rendered_application_buffer(&application, 140, 32);
    // Closing the picker semantically avoids Escape's intentional selection-clear precedence.
    application
        .handle_event(ApplicationEvent::Command(CommandId::CloseThemePicker))
        .unwrap();
    assert_composer_mark(&application, 140, "marked", true);
}

#[test]
fn composer_selection_clears_on_submit_and_session_switch() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let (_, first) = enter_session(&mut application, workspace.path());
    type_terminal_text(&mut application, "marked draft");
    let mark = |application: &mut Application| {
        let buffer = rendered_application_buffer(application, 100, 32);
        let start = text_position(&buffer, "marked draft");
        super::selection::drag(application, start, (start.0 + 5, start.1));
    };
    mark(&mut application);
    let second = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Another session",
        workspace.path(),
    );
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(second)))
        .unwrap();
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(first)))
        .unwrap();
    assert_composer_mark(&application, 100, "marked", false);
    mark(&mut application);
    let transition = composer_selection_key(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        matches!(transition, ApplicationTransition::AdmitPrompt { .. }),
        "{transition:?}"
    );
    type_terminal_text(&mut application, "marked draft");
    assert_composer_mark(&application, 100, "marked", false);
}

#[test]
fn composer_and_transcript_marks_replace_each_other_in_both_directions() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    enter_session(&mut application, workspace.path());
    type_terminal_text(&mut application, "marked draft");
    let buffer = rendered_application_buffer(&application, 100, 32);
    let transcript = text_position(&buffer, "Initial prompt");
    let composer = text_position(&buffer, "marked draft");
    for (start, end, marked, cleared) in [
        (
            transcript,
            (transcript.0 + 6, transcript.1),
            "Initial",
            "marked",
        ),
        (composer, (composer.0 + 5, composer.1), "marked", "Initial"),
        (
            transcript,
            (transcript.0 + 6, transcript.1),
            "Initial",
            "marked",
        ),
    ] {
        super::selection::drag(&mut application, start, end);
        assert_composer_mark(&application, 100, marked, true);
        assert_composer_mark(&application, 100, cleared, false);
    }
}

#[test]
fn composer_selection_focus_follows_a_reverse_drag_and_copy_leaves_it_there() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    type_terminal_text(&mut application, "alpha 界🙂 bravo");
    let buffer = rendered_application_buffer(&application, 100, 32);
    let start = text_position(&buffer, "alpha");
    super::selection::drag(
        &mut application,
        (start.0 + 9, start.1),
        (start.0 + 6, start.1),
    );
    let focus = Position::new(start.0 + 6, start.1);
    assert_eq!(rendered_application_cursor_at(&application, 100, 32), focus);
    assert_eq!(
        composer_selection_key(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard("界🙂".into())
    );
    assert_eq!(rendered_application_cursor_at(&application, 100, 32), focus);
    let buffer = rendered_application_buffer(&application, 100, 32);
    assert!(
        !buffer[(start.0 + 6, start.1)]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED)
    );
}

#[test]
fn composer_selection_escape_and_any_left_press_clear_the_mark() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    type_terminal_text(&mut application, "marked draft");
    let buffer = rendered_application_buffer(&application, 100, 32);
    let start = text_position(&buffer, "marked draft");
    super::selection::drag(&mut application, start, (start.0 + 5, start.1));
    composer_selection_key(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    assert_composer_mark(&application, 100, "marked", false);
    super::selection::drag(&mut application, start, (start.0 + 5, start.1));
    super::selection::mouse(
        &mut application,
        MouseEventKind::Down(MouseButton::Left),
        (99, 0),
    );
    assert_composer_mark(&application, 100, "marked", false);
}

#[test]
fn composer_selection_copies_after_a_resize_hides_the_composer() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    type_terminal_text(&mut application, "marked draft");
    let buffer = rendered_application_buffer(&application, 100, 32);
    let start = text_position(&buffer, "marked draft");
    super::selection::drag(&mut application, start, (start.0 + 5, start.1));
    application
        .handle_terminal_event(InputEvent::Resize(5, 2))
        .unwrap();
    rendered_application_buffer(&application, 5, 2);
    assert_eq!(
        composer_selection_key(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard("marked".into())
    );
    application
        .handle_terminal_event(InputEvent::Resize(100, 32))
        .unwrap();
    assert_composer_mark(&application, 100, "marked", false);
}

fn drag_composer_text(application: &mut Application, text: &str, start: u16, end: u16) {
    let buffer = rendered_application_buffer(application, 80, 30);
    let (x, y) = text_position(&buffer, text);
    for (kind, offset) in [
        (MouseEventKind::Down(MouseButton::Left), start),
        (MouseEventKind::Drag(MouseButton::Left), end),
        (MouseEventKind::Up(MouseButton::Left), end),
    ] {
        application
            .handle_terminal_event(InputEvent::Mouse(MouseEvent {
                kind,
                column: x + offset,
                row: y,
                modifiers: KeyModifiers::NONE,
            }))
            .unwrap();
    }
    assert!(
        rendered_application_buffer(application, 80, 30)[(x + start.min(end), y)]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED)
    );
}

#[test]
fn composer_selection_edits_replace_the_dragged_characters_and_position_the_cursor() {
    for (event, replacement) in [
        (
            InputEvent::Key(KeyEvent::new(KeyCode::Char('β'), KeyModifiers::NONE)),
            "β",
        ),
        (InputEvent::Paste("pasted🙂".to_owned()), "pasted🙂"),
        (
            InputEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
            "\n",
        ),
        (
            InputEvent::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL)),
            "\n",
        ),
        (
            InputEvent::Key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
            "",
        ),
        (
            InputEvent::Key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE)),
            "",
        ),
    ] {
        for (start, end) in [(2, 4), (4, 2)] {
            let workspace = workspace_dir();
            let mut application = connected_application(workspace.path());
            application
                .handle_terminal_event(InputEvent::Paste("a bravo z".to_owned()))
                .unwrap();
            drag_composer_text(&mut application, "a bravo z", start, end);
            application.handle_terminal_event(event.clone()).unwrap();
            let buffer = rendered_application_buffer(&application, 80, 30);
            let block = prompt_block(&buffer_rows(&buffer));
            for y in block.top as u16 + 1..buffer.area.bottom() {
                for x in block.left + 1..block.right {
                    assert!(
                        !buffer[(x, y)]
                            .modifier
                            .contains(ratatui::style::Modifier::REVERSED)
                    );
                }
            }
            let (cursor_x, cursor_y) = text_position(&buffer, "vo z");
            assert_eq!(
                rendered_application_cursor_at(&application, 80, 30),
                Position::new(cursor_x, cursor_y),
                "{event:?} leaves the cursor at the end of its replacement"
            );
            // The next character exposes where the edit left the cursor.
            type_terminal_text(&mut application, "!");
            let ApplicationTransition::CreateSession(request) = application
                .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                )))
                .unwrap()
            else {
                panic!("submit the edited draft");
            };
            assert_eq!(
                request.prompt.text,
                format!("a {replacement}!vo z"),
                "{event:?}"
            );
        }
    }
}

#[test]
fn enter_with_a_composer_selection_submits_the_whole_draft() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    type_terminal_text(&mut application, "alpha bravo charlie");
    drag_composer_text(&mut application, "alpha bravo charlie", 6, 10);
    let ApplicationTransition::CreateSession(request) = application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )))
        .unwrap()
    else {
        panic!("submit the whole draft");
    };
    assert_eq!(request.prompt.text, "alpha bravo charlie");
}

#[test]
fn typing_a_skill_trigger_over_a_selection_resyncs_completion_and_accepting_clears_it() {
    let skill = SkillDescriptor {
        id: SkillId::new("review-id"),
        name: "review".to_owned(),
        description: "Review guidance".to_owned(),
        scope: None,
    };
    let (_workspace, mut application) = application_with_skills(vec![skill.clone()], None);
    type_terminal_text(&mut application, "old");
    drag_composer_text(&mut application, "old", 0, 2);
    type_terminal_text(&mut application, "$");
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains(" Skills ")
    );
    // Establish a standing selection while the popup is open, then accept it.
    type_terminal_text(&mut application, "rev");
    drag_composer_text(&mut application, "$rev", 1, 2);
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Tab,
            KeyModifiers::NONE,
        )))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 80, 30);
    let (x, y) = text_position(&buffer, "$review");
    for column in x..x + 7 {
        assert!(
            !buffer[(column, y)]
                .modifier
                .contains(ratatui::style::Modifier::REVERSED)
        );
    }
    let ApplicationTransition::CreateSession(request) = application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )))
        .unwrap()
    else {
        panic!("submit completed skill");
    };
    assert_eq!(request.prompt.text, "$review ");
    assert_eq!(request.prompt.skill_invocations[0].skill_id, skill.id);
}

#[test]
fn deleting_half_a_bound_skill_drops_its_binding_and_rebases_the_following_skill() {
    let skill = SkillDescriptor {
        id: SkillId::new("review-id"),
        name: "review".to_owned(),
        description: "Review guidance".to_owned(),
        scope: None,
    };
    let (_workspace, mut application) = application_with_skills(vec![skill.clone()], None);
    application
        .handle_terminal_event(InputEvent::Paste("$review $review".to_owned()))
        .unwrap();
    drag_composer_text(&mut application, "$review $review", 0, 3);
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Delete,
            KeyModifiers::NONE,
        )))
        .unwrap();
    let ApplicationTransition::CreateSession(request) = application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )))
        .unwrap()
    else {
        panic!("submit the remaining ordinary text and skill");
    };
    assert_eq!(request.prompt.text, "iew $review");
    assert_eq!(request.prompt.skill_invocations.len(), 1);
    assert_eq!(request.prompt.skill_invocations[0].skill_id, skill.id);
    assert_eq!(request.prompt.skill_invocations[0].span.start, 4);
    assert_eq!(request.prompt.skill_invocations[0].span.end, 11);
}

#[test]
fn keyboard_selection_bindings_belong_only_to_the_composer() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let mut settings = shaman::protocol::EffectiveSettings::default();
    settings.sidebar.initial_visibility = shaman::protocol::SidebarVisibility::Hidden;
    crate::tui_rendering::support::deliver_settings(&mut application, settings);
    type_terminal_text(&mut application, "draft");
    let bindings = [
        (KeyCode::Left, CommandId::ExtendSelectionLeft),
        (KeyCode::Right, CommandId::ExtendSelectionRight),
        (KeyCode::Up, CommandId::ExtendSelectionUp),
        (KeyCode::Down, CommandId::ExtendSelectionDown),
        (KeyCode::Home, CommandId::ExtendSelectionLineStart),
        (KeyCode::End, CommandId::ExtendSelectionLineEnd),
    ];
    for (key, command) in &bindings {
        assert_eq!(
            application.command_for_terminal_input(InputEvent::Key(KeyEvent::new(
                *key,
                KeyModifiers::SHIFT
            ))),
            Some(command.clone()),
        );
    }
    composer_selection_key(&mut application, KeyCode::Home, KeyModifiers::SHIFT);
    assert_composer_mark(&application, 140, "draft", true);
    composer_selection_key(&mut application, KeyCode::Char('b'), KeyModifiers::CONTROL);
    for (key, command) in &bindings {
        assert_ne!(
            application.command_for_terminal_input(InputEvent::Key(KeyEvent::new(
                *key,
                KeyModifiers::SHIFT
            ))),
            Some(command.clone()),
        );
        composer_selection_key(&mut application, *key, KeyModifiers::SHIFT);
    }
    composer_selection_key(&mut application, KeyCode::Char('b'), KeyModifiers::CONTROL);
    assert_composer_mark(&application, 140, "draft", true);
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            shaman::tui::SemanticCommandId::ThemeList,
        )))
        .unwrap();
    for (key, command) in &bindings {
        assert_ne!(
            application.command_for_terminal_input(InputEvent::Key(KeyEvent::new(
                *key,
                KeyModifiers::SHIFT
            ))),
            Some(command.clone()),
        );
        composer_selection_key(&mut application, *key, KeyModifiers::SHIFT);
    }
    application
        .handle_event(ApplicationEvent::Command(CommandId::CloseThemePicker))
        .unwrap();
    assert_composer_mark(&application, 140, "draft", true);
}

#[test]
fn deleting_after_shrinking_a_keyboard_selection_keeps_the_draft_unmarked() {
    for (key, edited, submitted) in [
        (KeyCode::Backspace, "acd", "a!cd"),
        (KeyCode::Delete, "abd", "ab!d"),
    ] {
        let workspace = workspace_dir();
        let mut application = connected_application(workspace.path());
        type_terminal_text(&mut application, "abcd");
        for _ in 0..2 {
            composer_selection_key(&mut application, KeyCode::Left, KeyModifiers::NONE);
        }
        composer_selection_key(&mut application, KeyCode::Left, KeyModifiers::SHIFT);
        composer_selection_key(&mut application, KeyCode::Right, KeyModifiers::SHIFT);
        assert_composer_mark(&application, 100, "abcd", false);
        composer_selection_key(&mut application, key, KeyModifiers::NONE);
        assert_composer_mark(&application, 100, edited, false);
        type_terminal_text(&mut application, "!");
        let ApplicationTransition::CreateSession(request) =
            composer_selection_key(&mut application, KeyCode::Enter, KeyModifiers::NONE)
        else {
            panic!("submit the edited draft");
        };
        assert_eq!(request.prompt.text, submitted, "{key:?}");
    }
}

#[test]
fn keyboard_selection_keeps_anchor_when_focus_crosses_unicode_characters() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    type_terminal_text(&mut application, "a界🙂z");
    composer_selection_key(&mut application, KeyCode::Left, KeyModifiers::NONE);
    composer_selection_key(&mut application, KeyCode::Left, KeyModifiers::NONE);
    let buffer = rendered_application_buffer(&application, 100, 32);
    let start = text_position(&buffer, "a界");
    for (key, column, selected) in [
        (KeyCode::Left, 1, Some((1, 3))),
        (KeyCode::Right, 3, None),
        (KeyCode::Right, 5, Some((3, 5))),
        (KeyCode::Left, 3, None),
        (KeyCode::Left, 1, Some((1, 3))),
    ] {
        composer_selection_key(&mut application, key, KeyModifiers::SHIFT);
        assert_eq!(
            rendered_application_cursor_at(&application, 100, 32),
            Position::new(start.0 + column, start.1)
        );
        let buffer = rendered_application_buffer(&application, 100, 32);
        // Wide glyph continuation cells are normalized by the terminal backend.
        for column in [0, 1, 3, 5] {
            assert_eq!(
                buffer[(start.0 + column, start.1)]
                    .modifier
                    .contains(ratatui::style::Modifier::REVERSED),
                selected.is_some_and(|(from, to)| (from..to).contains(&column)),
            );
        }
    }
    assert_eq!(
        composer_selection_key(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard("界".into()),
    );
    assert_eq!(
        rendered_application_cursor_at(&application, 100, 32),
        Position::new(start.0 + 1, start.1)
    );
    assert_eq!(rendered_application_buffer(&application, 100, 32), buffer);
}

#[test]
fn keyboard_selection_extends_by_painted_rows_and_to_draft_edges_without_history() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    type_terminal_text(&mut application, "old history");
    let ApplicationTransition::CreateSession(created) =
        composer_selection_key(&mut application, KeyCode::Enter, KeyModifiers::NONE)
    else {
        panic!("first prompt creates a session");
    };
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
            failed_session_snapshot(
                SessionId::new(),
                created.prompt.id,
                &created.prompt.text,
                workspace.path(),
            ),
        )))
        .unwrap();
    // Prove history is populated, then leave its walk before drafting.
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    let cursor = rendered_application_cursor_at(&application, 100, 32);
    let buffer = rendered_application_buffer(&application, 100, 32);
    let row: String = (cursor.x..cursor.x + 11)
        .map(|x| buffer[(x, cursor.y)].symbol())
        .collect();
    assert_eq!(row, "old history");
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::NONE);
    application
        .handle_event(write_draft("alpha\nbravo\ncharlie"))
        .unwrap();
    composer_selection_key(&mut application, KeyCode::Home, KeyModifiers::NONE);
    composer_selection_key(&mut application, KeyCode::Right, KeyModifiers::NONE);
    composer_selection_key(&mut application, KeyCode::Right, KeyModifiers::NONE);
    let original = rendered_application_buffer(&application, 100, 32);
    let first = text_position(&original, "alpha");
    let last = text_position(&original, "charlie");
    for (selected, focus) in [
        (["", "avo", "ch"], Position::new(first.0 + 2, first.1 + 1)),
        (["pha", "bravo", "ch"], Position::new(first.0 + 2, first.1)),
        (["alpha", "bravo", "ch"], Position::new(first.0, first.1)),
    ] {
        composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::SHIFT);
        assert_eq!(rendered_application_cursor_at(&application, 100, 32), focus);
        for text in selected.into_iter().filter(|text| !text.is_empty()) {
            assert_composer_mark(&application, 100, text, true);
        }
        assert_composer_mark(&application, 100, "arlie", false);
    }
    assert_eq!(
        composer_selection_key(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard("alpha\nbravo\nch".into()),
    );
    for _ in 0..4 {
        composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::SHIFT);
    }
    assert_composer_mark(&application, 100, "alpha", true);
    assert_composer_mark(&application, 100, "bravo", true);
    assert_composer_mark(&application, 100, "charlie", true);
    assert_eq!(
        rendered_application_cursor_at(&application, 100, 32),
        Position::new(last.0 + 7, last.1)
    );
    assert_eq!(
        composer_selection_key(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard("alpha\nbravo\ncharlie".into()),
    );
    assert_eq!(rendered_application_buffer(&application, 100, 32), original);
}

#[test]
fn keyboard_selection_line_edges_and_plain_motion_collapse_or_clear_from_focus() {
    for (key, column, line) in [
        (KeyCode::Left, 1, 1),
        (KeyCode::Right, 3, 1),
        (KeyCode::Up, 3, 0),
        (KeyCode::Down, 3, 2),
        (KeyCode::Home, 0, 1),
        (KeyCode::End, 5, 1),
    ] {
        let workspace = workspace_dir();
        let mut application = connected_application(workspace.path());
        application
            .handle_event(write_draft("alpha\nbravo\ncharm"))
            .unwrap();
        composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
        composer_selection_key(&mut application, KeyCode::Home, KeyModifiers::NONE);
        composer_selection_key(&mut application, KeyCode::Right, KeyModifiers::NONE);
        composer_selection_key(&mut application, KeyCode::Right, KeyModifiers::SHIFT);
        composer_selection_key(&mut application, KeyCode::Right, KeyModifiers::SHIFT);
        assert_composer_mark(&application, 100, "ra", true);
        composer_selection_key(&mut application, key, KeyModifiers::NONE);
        assert_composer_mark(&application, 100, "bravo", false);
        let buffer = rendered_application_buffer(&application, 100, 32);
        let start = text_position(&buffer, "alpha");
        assert_eq!(
            rendered_application_cursor_at(&application, 100, 32),
            Position::new(start.0 + column, start.1 + line)
        );
    }
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    application
        .handle_event(write_draft("alpha\nbravo\ncharm"))
        .unwrap();
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::NONE);
    composer_selection_key(&mut application, KeyCode::Home, KeyModifiers::SHIFT);
    assert_composer_mark(&application, 100, "bravo", true);
    assert_composer_mark(&application, 100, "alpha", false);
    composer_selection_key(&mut application, KeyCode::Left, KeyModifiers::NONE);
    composer_selection_key(&mut application, KeyCode::End, KeyModifiers::SHIFT);
    assert_composer_mark(&application, 100, "bravo", true);
    assert_eq!(
        composer_selection_key(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard("bravo".into()),
    );
}

#[test]
fn keyboard_selection_takes_transcript_mark_but_typing_leaves_it() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    enter_session(&mut application, workspace.path());
    type_terminal_text(&mut application, "draft");
    let buffer = rendered_application_buffer(&application, 100, 32);
    let transcript = text_position(&buffer, "Initial prompt");
    super::selection::drag(
        &mut application,
        transcript,
        (transcript.0 + 6, transcript.1),
    );
    type_terminal_text(&mut application, "z");
    assert_composer_mark(&application, 100, "Initial", true);
    composer_selection_key(&mut application, KeyCode::Left, KeyModifiers::SHIFT);
    assert_composer_mark(&application, 100, "Initial", false);
    assert_eq!(
        composer_selection_key(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard("z".into()),
    );
}

#[test]
fn keyboard_selection_continues_mouse_anchor_and_escapes_before_completion_popup() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    type_terminal_text(&mut application, "abcdef");
    let buffer = rendered_application_buffer(&application, 100, 32);
    let start = text_position(&buffer, "abcdef");
    super::selection::drag(
        &mut application,
        (start.0 + 1, start.1),
        (start.0 + 2, start.1),
    );
    composer_selection_key(&mut application, KeyCode::Right, KeyModifiers::SHIFT);
    assert_eq!(
        composer_selection_key(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard("bcd".into()),
    );
    let (_workspace, mut application) = application_with_skills(
        vec![SkillDescriptor {
            id: SkillId::new("review-id"),
            name: "review".to_owned(),
            description: "Review changes".to_owned(),
            scope: None,
        }],
        None,
    );
    type_terminal_text(&mut application, "$rev");
    composer_selection_key(&mut application, KeyCode::Left, KeyModifiers::NONE);
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains(" Skills ")
    );
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::SHIFT);
    assert_eq!(
        composer_selection_key(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard("$re".into()),
    );
    composer_selection_key(&mut application, KeyCode::End, KeyModifiers::NONE);
    composer_selection_key(&mut application, KeyCode::Left, KeyModifiers::NONE);
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains(" Skills ")
    );
    composer_selection_key(&mut application, KeyCode::Down, KeyModifiers::SHIFT);
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains(" Skills ")
    );
    let buffer = rendered_application_buffer(&application, 100, 32);
    let focus = rendered_application_cursor_at(&application, 100, 32);
    assert!(
        buffer[(focus.x - 1, focus.y)]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED)
    );
    composer_selection_key(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    let buffer = rendered_application_buffer(&application, 100, 32);
    assert!(
        !buffer[(focus.x - 1, focus.y)]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED)
    );
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains(" Skills ")
    );
    composer_selection_key(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains(" Skills ")
    );
}

#[test]
fn select_all_highlights_draft_spaces_without_padding_and_repeating_preserves_focus() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    application
        .handle_terminal_event(InputEvent::Paste("alpha  \nbravo  ".to_owned()))
        .unwrap();
    assert_eq!(
        application.command_for_terminal_input(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::CONTROL
        ))),
        Some(CommandId::SelectAll),
    );
    composer_selection_key(&mut application, KeyCode::Char('a'), KeyModifiers::CONTROL);
    for line in ["alpha  ", "bravo  "] {
        assert_composer_mark(&application, 100, line, true);
        let buffer = rendered_application_buffer(&application, 100, 32);
        let (x, y) = text_position(&buffer, line);
        assert!(
            !buffer[(x + line.len() as u16, y)]
                .modifier
                .contains(ratatui::style::Modifier::REVERSED)
        );
    }
    let selected = rendered_application_buffer(&application, 100, 32);
    let focus = rendered_application_cursor_at(&application, 100, 32);
    composer_selection_key(&mut application, KeyCode::Char('a'), KeyModifiers::CONTROL);
    assert_eq!(rendered_application_buffer(&application, 100, 32), selected);
    assert_eq!(rendered_application_cursor_at(&application, 100, 32), focus);

    // A whole draft selected backwards must retain its focus at the start.
    composer_selection_key(&mut application, KeyCode::Right, KeyModifiers::NONE);
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::SHIFT);
    composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::SHIFT);
    let focus = rendered_application_cursor_at(&application, 100, 32);
    composer_selection_key(&mut application, KeyCode::Char('a'), KeyModifiers::CONTROL);
    assert_eq!(rendered_application_cursor_at(&application, 100, 32), focus);
    assert_eq!(
        composer_selection_key(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard("alpha\nbravo".into()),
    );
    assert_eq!(rendered_application_cursor_at(&application, 100, 32), focus);
    assert_composer_mark(&application, 100, "alpha", false);
}

#[test]
fn select_all_empty_draft_preserves_transcript_selection_and_new_selection_replaces_it() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    enter_session(&mut application, workspace.path());
    let buffer = rendered_application_buffer(&application, 100, 32);
    let transcript = text_position(&buffer, "Initial prompt");
    super::selection::drag(
        &mut application,
        transcript,
        (transcript.0 + 6, transcript.1),
    );
    let before = rendered_application_buffer(&application, 100, 32);
    let focus = rendered_application_cursor_at(&application, 100, 32);
    composer_selection_key(&mut application, KeyCode::Char('a'), KeyModifiers::CONTROL);
    assert_eq!(rendered_application_buffer(&application, 100, 32), before);
    assert_eq!(rendered_application_cursor_at(&application, 100, 32), focus);
    type_terminal_text(&mut application, "draft");
    composer_selection_key(&mut application, KeyCode::Char('a'), KeyModifiers::CONTROL);
    assert_composer_mark(&application, 100, "Initial", false);
    assert_composer_mark(&application, 100, "draft", true);
}

#[test]
fn cut_copies_exact_plain_text_in_both_modes_and_without_selection_remains_leader() {
    for copy in [
        shaman::protocol::TextSelectionCopy::Manual,
        shaman::protocol::TextSelectionCopy::Release,
    ] {
        let workspace = workspace_dir();
        let mut application = connected_application(workspace.path());
        let mut settings = shaman::protocol::EffectiveSettings::default();
        settings.text_selection.copy = copy;
        crate::tui_rendering::support::deliver_settings(&mut application, settings);
        application
            .handle_terminal_event(InputEvent::Paste("keep 界  \ntail  ".to_owned()))
            .unwrap();
        composer_selection_key(&mut application, KeyCode::Up, KeyModifiers::SHIFT);
        composer_selection_key(&mut application, KeyCode::Home, KeyModifiers::SHIFT);
        // Move focus forward while preserving the anchor at the draft's end.
        for _ in 0..5 {
            composer_selection_key(&mut application, KeyCode::Right, KeyModifiers::SHIFT);
        }
        let cut_key = InputEvent::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
        assert_eq!(
            application.command_for_terminal_input(cut_key.clone()),
            Some(CommandId::CutSelection)
        );
        assert_eq!(
            application.handle_terminal_event(cut_key.clone()).unwrap(),
            ApplicationTransition::CopyToClipboard("界  \ntail  ".into())
        );
        assert_composer_mark(&application, 100, "keep ", false);
        type_terminal_text(&mut application, "here");
        assert_composer_mark(&application, 100, "keep here", false);
        assert_eq!(
            application.command_for_terminal_input(cut_key.clone()),
            Some(CommandId::BeginLeader)
        );
        application.handle_terminal_event(cut_key).unwrap();
        // The existing leader command opens the Theme picker.
        composer_selection_key(&mut application, KeyCode::Char('t'), KeyModifiers::NONE);
        assert!(
            rendered_application_rows(&application)
                .join("\n")
                .contains("Themes")
        );
    }
}

#[test]
fn select_all_and_cut_work_with_completion_popup() {
    let (_workspace, mut application) = application_with_skills(
        vec![SkillDescriptor {
            id: SkillId::new("review-id"),
            name: "review".to_owned(),
            description: "Review changes".to_owned(),
            scope: None,
        }],
        None,
    );
    type_terminal_text(&mut application, "$rev");
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains(" Skills ")
    );
    composer_selection_key(&mut application, KeyCode::Char('a'), KeyModifiers::CONTROL);
    let buffer = rendered_application_buffer(&application, 100, 32);
    let focus = rendered_application_cursor_at(&application, 100, 32);
    for x in focus.x - 4..focus.x {
        assert!(
            buffer[(x, focus.y)]
                .modifier
                .contains(ratatui::style::Modifier::REVERSED)
        );
    }
    assert_eq!(
        composer_selection_key(&mut application, KeyCode::Char('x'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard("$rev".into())
    );
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains(" Skills ")
    );
    type_terminal_text(&mut application, "replaced");
    assert_composer_mark(&application, 100, "replaced", false);
}

#[test]
fn select_all_and_cut_bindings_leave_sidebar_and_picker_ownership_alone() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let mut settings = shaman::protocol::EffectiveSettings::default();
    settings.sidebar.initial_visibility = shaman::protocol::SidebarVisibility::Hidden;
    crate::tui_rendering::support::deliver_settings(&mut application, settings);
    type_terminal_text(&mut application, "draft");
    composer_selection_key(&mut application, KeyCode::Home, KeyModifiers::SHIFT);
    for sidebar in [true, false] {
        if sidebar {
            composer_selection_key(&mut application, KeyCode::Char('b'), KeyModifiers::CONTROL);
        } else {
            application
                .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                    shaman::tui::SemanticCommandId::ThemeList,
                )))
                .unwrap();
        }
        for (key, command) in [('a', CommandId::SelectAll), ('x', CommandId::CutSelection)] {
            assert_ne!(
                application.command_for_terminal_input(InputEvent::Key(KeyEvent::new(
                    KeyCode::Char(key),
                    KeyModifiers::CONTROL
                ))),
                Some(command)
            );
            composer_selection_key(&mut application, KeyCode::Char(key), KeyModifiers::CONTROL);
        }
        if sidebar {
            composer_selection_key(&mut application, KeyCode::Char('b'), KeyModifiers::CONTROL);
        } else {
            application
                .handle_event(ApplicationEvent::Command(CommandId::CloseThemePicker))
                .unwrap();
        }
        assert_composer_mark(&application, 140, "draft", true);
    }
}

#[test]
fn context_fill_footer_formats_partial_zero_and_over_capacity_measurements() {
    for (fill, cost, expected) in [
        (
            Some(ContextFill {
                occupied_tokens: 12_400,
                capacity_tokens: Some(200_000),
            }),
            Some(0.42),
            Some("12.4K (6%) · $0.42"),
        ),
        (
            Some(ContextFill {
                occupied_tokens: 12_400,
                capacity_tokens: None,
            }),
            None,
            Some("12.4K"),
        ),
        (
            Some(ContextFill {
                occupied_tokens: 12_400,
                capacity_tokens: Some(0),
            }),
            None,
            Some("12.4K"),
        ),
        (
            Some(ContextFill {
                occupied_tokens: 0,
                capacity_tokens: Some(100),
            }),
            Some(0.0),
            Some("0 (0%)"),
        ),
        (
            Some(ContextFill {
                occupied_tokens: 126,
                capacity_tokens: Some(100),
            }),
            None,
            Some("126 (126%)"),
        ),
        (
            Some(ContextFill {
                occupied_tokens: 1,
                capacity_tokens: Some(8),
            }),
            None,
            Some("1 (13%)"),
        ),
        (None, Some(0.42), Some("$0.42")),
        (None, Some(1.2), Some("$1.20")),
        (None, Some(10.0), Some("$10.00")),
        (None, Some(0.0), None),
        (None, None, None),
    ] {
        let workspace = workspace_dir();
        let mut snapshot = failed_session_snapshot(
            SessionId::new(),
            PromptId::new(),
            "Read occupancy",
            workspace.path(),
        );
        snapshot.session.context_fill = fill;
        snapshot.turns[0].usage = Some(Usage {
            fresh_input_tokens: Some(999_999),
            ..Usage::default()
        });
        snapshot.turns[0].cost = cost.and_then(Cost::from_usd);
        snapshot.turns[0].cost_basis = cost.map(|_| CostBasis::Reported);
        let mut app = connected_application(workspace.path());
        app.handle_event(ApplicationEvent::SessionAttached(snapshot))
            .unwrap();
        let rows = rendered_application_rows(&app);
        let footer = rows.last().unwrap();
        assert!(
            !footer.contains("1M"),
            "cumulative usage never fills missing occupancy: {footer}"
        );
        if let Some(expected) = expected {
            assert!(footer.contains(expected), "expected {expected}: {footer}");
        } else {
            assert!(!footer.contains('$') && !footer.contains('%'));
        }
        if fill.is_none() {
            assert!(!footer.contains('%'));
        }
    }
}

/// An Application whose presentation clock a test moves by hand, in
/// milliseconds from where it began.
fn application_on_a_stopped_clock() -> (Application, std::sync::Arc<std::sync::atomic::AtomicU64>) {
    let elapsed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let observed = std::sync::Arc::clone(&elapsed);
    let origin = std::time::Instant::now();
    let application = Application::default().with_presentation_clock(move || {
        origin
            + std::time::Duration::from_millis(observed.load(std::sync::atomic::Ordering::Relaxed))
    });
    (application, elapsed)
}

/// The cell the composer's caret stands on, as the run loop draws it: the
/// frame, and then the caret over it.
fn caret_cell(application: &Application) -> ratatui::buffer::Cell {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 15))
        .expect("create test terminal");
    terminal
        .draw(|frame| {
            application.render(frame);
            application.render_caret(frame);
        })
        .expect("render the frame and its caret");
    let caret = terminal
        .get_cursor_position()
        .expect("read where the caret is parked");
    terminal.backend().buffer()[(caret.x, caret.y)].clone()
}

/// The same cell as the frame alone draws it, with no caret over it.
fn cell_beneath_the_caret(application: &Application) -> ratatui::buffer::Cell {
    let caret = rendered_application_cursor_at(application, 80, 15);
    rendered_application_buffer(application, 80, 15)[(caret.x, caret.y)].clone()
}

/// Whether a lit caret is drawn: a block of its own colour over the cell.
fn caret_is_lit(application: &Application) -> bool {
    caret_cell(application).bg != cell_beneath_the_caret(application).bg
}

/// A little over half of the caret's blink.
const HALF_A_BLINK: u64 = 540;

#[test]
fn the_composer_draws_its_own_caret_and_blinks_it() {
    use std::sync::atomic::Ordering;
    let (application, clock) = application_on_a_stopped_clock();

    assert!(caret_is_lit(&application), "the caret begins lit");
    clock.store(HALF_A_BLINK, Ordering::Relaxed);
    assert!(!caret_is_lit(&application), "the caret goes dark");
    clock.store(HALF_A_BLINK * 2, Ordering::Relaxed);
    assert!(caret_is_lit(&application), "the caret is lit again");
}

#[test]
fn typing_keeps_the_caret_lit() {
    use std::sync::atomic::Ordering;
    let (mut application, clock) = application_on_a_stopped_clock();

    clock.store(HALF_A_BLINK, Ordering::Relaxed);
    assert!(!caret_is_lit(&application));
    type_terminal_text(&mut application, "a");
    assert!(caret_is_lit(&application), "a key lights a dark caret");
    clock.store(HALF_A_BLINK * 2 - 20, Ordering::Relaxed);
    assert!(
        caret_is_lit(&application),
        "the blink begins afresh from the key, so the caret holds lit"
    );
}

/// A key no mode has a use for changes nothing else on screen, so the frame
/// that lights the caret has to be asked for by the caret itself.
#[test]
fn a_key_that_does_nothing_else_still_asks_for_the_frame_that_lights_the_caret() {
    use std::sync::atomic::Ordering;
    let (mut application, clock) = application_on_a_stopped_clock();
    let unbound = || InputEvent::Key(KeyEvent::new(KeyCode::F(20), KeyModifiers::NONE));

    let lit = application
        .take_terminal_event(unbound())
        .expect("take an unbound key");
    assert!(!lit.changed, "a lit caret looks the same after the key");

    clock.store(HALF_A_BLINK, Ordering::Relaxed);
    let dark = application
        .take_terminal_event(unbound())
        .expect("take an unbound key");
    assert!(dark.changed, "a dark caret is lit by the key");
}

#[test]
fn a_window_without_the_keys_shows_a_steady_muted_caret() {
    use std::sync::atomic::Ordering;
    let (mut application, clock) = application_on_a_stopped_clock();
    let lit = caret_cell(&application);
    let beneath = cell_beneath_the_caret(&application);
    assert_ne!(lit.bg, beneath.bg);

    let lost = application
        .take_terminal_event(InputEvent::FocusLost)
        .expect("lose the window's focus");
    assert!(lost.changed, "losing the keys changes the caret");
    let muted = caret_cell(&application);
    assert!(
        muted.bg != beneath.bg && muted.bg != lit.bg,
        "the caret is a block of a colour of its own"
    );
    clock.store(HALF_A_BLINK, Ordering::Relaxed);
    assert_eq!(caret_cell(&application), muted, "and it does not blink");

    let gained = application
        .take_terminal_event(InputEvent::FocusGained)
        .expect("regain the window's focus");
    assert!(gained.changed);
    assert_eq!(caret_cell(&application), lit, "the caret comes back lit");
}

#[test]
fn a_caret_behind_an_overlay_is_not_drawn() {
    let (mut application, _clock) = application_on_a_stopped_clock();
    assert!(caret_is_lit(&application));

    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            shaman::tui::SemanticCommandId::ThemeList,
        )))
        .expect("open the Theme picker");

    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 15))
        .expect("create test terminal");
    let with_caret = terminal
        .draw(|frame| {
            application.render(frame);
            application.render_caret(frame);
        })
        .expect("render the frame and its caret")
        .buffer
        .clone();
    assert_eq!(
        with_caret,
        rendered_application_buffer(&application, 80, 15),
        "no caret is drawn while a picker holds the keys"
    );
}

/// What a frame draws is a matter of the Application's state alone: the
/// caret is drawn over it, so no frame changes with the caret's blink.
#[test]
fn the_frame_itself_does_not_change_as_the_caret_blinks() {
    use std::sync::atomic::Ordering;
    let (application, clock) = application_on_a_stopped_clock();
    let lit = rendered_application_buffer(&application, 80, 15);
    clock.store(HALF_A_BLINK, Ordering::Relaxed);
    assert_eq!(rendered_application_buffer(&application, 80, 15), lit);
}

#[test]
fn model_mention_completion_edits_one_unit_then_submits_only_the_reference() {
    use crate::tui_rendering::support::{deliver_remotes, remote_granting};
    use shaman::protocol::{
        ModelAvailability, ModelCatalog, Origin, ProviderCatalogStatus, ProviderModelCatalog,
    };
    let workspace = workspace_dir();
    let mut app = Application::new(workspace.path(), Default::default());
    app.handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
        ready_health(Uuid::new_v4(), 42).with_new_session_agent_selection(Some(AgentSelection {
            provider: ProviderId::new("codex"),
            model: ModelId::new("gpt-fixture"),
            options: vec![],
        })),
    )))
    .unwrap();
    deliver_remotes(&mut app, vec![remote_granting("desk", None)]);
    let desk = Origin::Remote("desk".into());
    let catalog = ModelCatalog {
        providers: vec![ProviderModelCatalog {
            provider: ProviderId::new("copilot"),
            display_name: "Copilot".into(),
            models: vec![crate::tui_rendering::support::model_descriptor(
                "copilot",
                "opus-4",
                "Opus 4",
                true,
                ModelAvailability::Available,
            )],
            status: ProviderCatalogStatus::Fresh,
            kind: None,
            capabilities: None,
            approval_posture: None,
        }],
    };
    app.handle_event(ApplicationEvent::Command(CommandId::InsertText(
        "Ask &copilot/op".into(),
    )))
    .unwrap();
    assert!(app.take_provider_asks().iter().any(|ask| matches!(
        ask, ApplicationTransition::ReconcileCatalogOrigins { catalog_origins, .. }
            if catalog_origins.contains(&desk)
    )));
    app.handle_event(ApplicationEvent::Managed(ManagedEvent::ModelCatalog(
        catalog.clone(),
    )))
    .unwrap();
    let list = rendered_application_rows(&app).join("\n");
    assert!(
        list.contains(" Models ") && list.contains("Opus 4") && list.contains("local"),
        "{list}"
    );
    app.handle_event(ApplicationEvent::OriginCatalog {
        origin: desk,
        event: ManagedEvent::ModelCatalog(catalog),
    })
    .unwrap();
    let icon = shaman_icons::provider_glyph("copilot").unwrap();
    assert!(!list.contains(icon));
    let mut settings = shaman::protocol::EffectiveSettings::default();
    settings.appearance.show_icons = true;
    crate::tui_rendering::support::deliver_settings(&mut app, settings);
    let merged = rendered_application_rows(&app).join("\n");
    assert!(
        merged.contains(&format!("{icon} Copilot · Opus 4")),
        "{merged}"
    );
    assert!(merged.contains("local, desk"), "{merged}");
    for command in [
        CommandId::ConfirmSelectedCompletion,
        CommandId::DeleteBackward,
        CommandId::DeleteBackward,
        CommandId::InsertText("&opu".into()),
        CommandId::ConfirmSelectedCompletion,
        CommandId::InsertText("please".into()),
    ] {
        app.handle_event(ApplicationEvent::Command(command))
            .unwrap();
    }
    let ApplicationTransition::CreateSession(created) = app
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .unwrap()
    else {
        panic!("expected a prompt")
    };
    assert_eq!(created.prompt.text, "Ask model:copilot/opus-4 please");
    assert!(created.prompt.skill_invocations.is_empty());
}

/// `count` Skills named in the order a completion lists them.
fn numbered_skills(count: usize) -> Vec<SkillDescriptor> {
    (1..=count)
        .map(|index| SkillDescriptor {
            id: SkillId::new(format!("skill-{index:02}-id")),
            name: format!("skill-{index:02}"),
            description: "Listed".to_owned(),
            scope: None,
        })
        .collect()
}

/// The Skills a completion shows on a frame `width` by 40, top to bottom.
fn listed_skills(application: &Application, width: u16) -> Vec<String> {
    rendered_application_rows_at(application, width, 40)
        .iter()
        .filter_map(|row| {
            // The list stands left of the pane naming the selected Skill.
            let at = row.find("$skill-")?;
            Some(row[at + 1..at + "$skill-00".len()].to_owned())
        })
        .collect()
}

fn press_key(application: &mut Application, code: KeyCode) {
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)))
        .expect("press a key");
}

#[test]
fn keying_down_a_long_completion_reaches_every_match_before_wrapping() {
    // Narrow enough for one-line rows, and wide enough for the split pane.
    for width in [60, 120] {
        let (_workspace, mut application) = application_with_skills(numbered_skills(25), None);
        type_terminal_text(&mut application, "$skill");

        let opened = listed_skills(&application, width);
        assert_eq!(opened.len(), 10, "{width}: {opened:?}");
        assert_eq!(opened[0], "skill-01");
        let title = |application: &Application| {
            rendered_application_rows_at(application, width, 40).join("\n")
        };
        assert!(title(&application).contains("Skills 1/25"));

        for _ in 0..10 {
            press_key(&mut application, KeyCode::Down);
            title(&application);
        }
        let walked = listed_skills(&application, width);
        assert_eq!(walked.len(), 10, "{width}: {walked:?}");
        assert!(walked.contains(&"skill-11".to_owned()), "{walked:?}");
        assert!(!walked.contains(&"skill-01".to_owned()), "{walked:?}");
        assert!(title(&application).contains("Skills 11/25"));

        for _ in 0..14 {
            press_key(&mut application, KeyCode::Down);
        }
        assert!(title(&application).contains("Skills 25/25"));
        press_key(&mut application, KeyCode::Down);
        assert!(title(&application).contains("Skills 1/25"), "the end wraps");
        press_key(&mut application, KeyCode::Up);
        press_key(&mut application, KeyCode::Enter);
        assert!(title(&application).contains("$skill-25"));
    }
}

#[test]
fn a_completion_that_fits_says_no_count() {
    let (_workspace, mut application) = application_with_skills(numbered_skills(10), None);
    type_terminal_text(&mut application, "$skill");
    let drawn = rendered_application_rows_at(&application, 60, 40).join("\n");
    assert!(drawn.contains(" Skills ─"), "{drawn}");
}

#[test]
fn the_wheel_over_a_completion_scrolls_it_and_leaves_the_selection() {
    let (_workspace, mut application) = application_with_skills(numbered_skills(25), None);
    type_terminal_text(&mut application, "$skill");
    let buffer = rendered_application_buffer(&application, 60, 40);
    let (column, row) = text_position(&buffer, "$skill-05");
    let wheel = |application: &mut Application, kind, row| {
        application
            .handle_terminal_event(InputEvent::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }))
            .expect("turn the wheel");
        listed_skills(application, 60)
    };

    let scrolled = wheel(&mut application, MouseEventKind::ScrollDown, row);
    assert_ne!(scrolled[0], "skill-01", "{scrolled:?}");
    assert!(
        rendered_application_rows_at(&application, 60, 40)
            .join("\n")
            .contains("Skills 1/25"),
        "wheeling chooses nothing"
    );
    for _ in 0..20 {
        wheel(&mut application, MouseEventKind::ScrollDown, row);
    }
    let foot = listed_skills(&application, 60);
    assert_eq!(foot.len(), 10, "{foot:?}");
    assert_eq!(foot[9], "skill-25");
    assert_eq!(
        wheel(&mut application, MouseEventKind::ScrollUp, 0),
        foot,
        "the wheel elsewhere leaves the list alone"
    );

    press_key(&mut application, KeyCode::Down);
    let revealed = listed_skills(&application, 60);
    assert!(revealed.contains(&"skill-02".to_owned()), "{revealed:?}");
}

#[test]
fn a_catalog_warning_stays_beneath_a_long_list_of_one_line_rows() {
    let (workspace, mut application) = application_with_skills(numbered_skills(25), None);
    let request = SkillCatalogRequest {
        provider: ProviderId::new("codex"),
        execution_directory: shaman::protocol::ExecutionDirectory {
            path: workspace.path().to_owned(),
        },
    };
    application
        .handle_event(ApplicationEvent::SkillsListed {
            request: request.clone(),
            catalog: SkillCatalog {
                provider: request.provider,
                execution_directory: request.execution_directory,
                skills: numbered_skills(25),
                capabilities: SkillCatalogCapabilities {
                    max_distinct_invocations: None,
                    supported_deliveries: vec![SkillPromptDelivery::Initial],
                },
                status: SkillCatalogStatus::Fresh {
                    warning: Some("One skill failed to load".to_owned()),
                },
            },
        })
        .expect("load skill catalog");
    type_terminal_text(&mut application, "$skill");

    let buffer = rendered_application_buffer(&application, 60, 40);
    assert_eq!(listed_skills(&application, 60).len(), 10);
    let (_, last) = text_position(&buffer, "$skill-10");
    let (_, warning) = text_position(&buffer, "One skill failed to load");
    assert_eq!(warning, last + 1, "the warning stands beneath the list");
}
