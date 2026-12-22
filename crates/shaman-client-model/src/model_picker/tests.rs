use shaman_protocol::{
    AgentId, AgentIdentity, AgentSelection, ApprovalPosture, ApprovalPostureApplication,
    ClaudePermissionMode, CodexApprovalPolicy, CodexSandboxMode, CopilotPermissions,
    EffectiveSettings, ModelAdvisory, ModelAdvisorySeverity, ModelAvailability, ModelCatalog,
    ModelDescriptor, ModelDetails, ModelId, ModelOptionChoice, ModelOptionChoiceId,
    ModelOptionDescriptor, ModelOptionId, ModelOptionKind, ModelOptionRole, ModelOptionValue,
    ModelPrice, ModelPriceCategory, ModelPriceTier, ModelPrices, Origin, ProviderCatalogStatus,
    ProviderId, ProviderModelCatalog, ProviderUnavailability, SessionApprovalPosture,
    SessionReference, SessionStatus, SessionTimestamp, Turn, TurnId, TurnStatus,
    UpdateApprovalPostureRequest, Workspace,
};

use super::*;
use crate::{
    client::ClientModel,
    entrance::{ClientEvent, ReaderAct},
    fixtures,
};

fn reasoning_option(default: &str) -> ModelOptionDescriptor {
    ModelOptionDescriptor {
        id: ModelOptionId::new("reasoning_effort"),
        label: "Reasoning effort".to_owned(),
        description: Some("How much reasoning to spend".to_owned()),
        role: ModelOptionRole::ReasoningEffort,
        kind: ModelOptionKind::Select {
            choices: vec![
                ModelOptionChoice {
                    id: ModelOptionChoiceId::new("low"),
                    label: "Low".to_owned(),
                    description: None,
                    availability: ModelAvailability::Available,
                },
                ModelOptionChoice {
                    id: ModelOptionChoiceId::new("medium"),
                    label: "Medium".to_owned(),
                    description: None,
                    availability: ModelAvailability::Available,
                },
                ModelOptionChoice {
                    id: ModelOptionChoiceId::new("high"),
                    label: "High".to_owned(),
                    description: None,
                    availability: ModelAvailability::Available,
                },
            ],
            default: ModelOptionChoiceId::new(default),
        },
    }
}

fn routing_tier_option() -> ModelOptionDescriptor {
    ModelOptionDescriptor {
        id: ModelOptionId::new("routing_tier"),
        label: "Routing tier".to_owned(),
        description: None,
        role: ModelOptionRole::RoutingTier,
        kind: ModelOptionKind::Select {
            choices: vec![
                ModelOptionChoice {
                    id: ModelOptionChoiceId::new("standard"),
                    label: "Standard".to_owned(),
                    description: None,
                    availability: ModelAvailability::Available,
                },
                ModelOptionChoice {
                    id: ModelOptionChoiceId::new("hydrafusion"),
                    label: "High".to_owned(),
                    description: None,
                    availability: ModelAvailability::Available,
                },
            ],
            default: ModelOptionChoiceId::new("standard"),
        },
    }
}

fn claude_sonnet() -> ModelDescriptor {
    ModelDescriptor {
        provider: ProviderId::new("claude"),
        id: ModelId::new("claude-sonnet-4-6"),
        display_name: "Sonnet 4.6".to_owned(),
        description: "Fast everyday coding model".to_owned(),
        is_default: true,
        availability: ModelAvailability::Available,
        options: vec![
            reasoning_option("medium"),
            ModelOptionDescriptor {
                id: ModelOptionId::new("fast"),
                label: "Speed".to_owned(),
                description: None,
                role: ModelOptionRole::Speed,
                kind: ModelOptionKind::Toggle { default: false },
            },
        ],
        details: ModelDetails {
            price_category: Some(ModelPriceCategory::Medium),
            context_window_tokens: Some(200_000),
            output_limit_tokens: Some(64_000),
            accepts_images: Some(true),
            prices: Some(ModelPrices {
                unit: "USD".to_owned(),
                per_tokens: 1_000_000,
                tiers: vec![ModelPriceTier {
                    label: "Standard".to_owned(),
                    max_prompt_tokens: Some(200_000),
                    input: ModelPrice::from_units(3.0),
                    output: ModelPrice::from_units(15.0),
                    cache_read: ModelPrice::from_units(0.3),
                    cache_write: ModelPrice::from_units(3.75),
                    cache_write_1h: None,
                }],
            }),
            advisories: vec![
                ModelAdvisory {
                    severity: ModelAdvisorySeverity::Warning,
                    title: Some("Data retention".to_owned()),
                    text: "Prompts may be logged per [policy](https://example.test/policy)."
                        .to_owned(),
                },
                ModelAdvisory {
                    severity: ModelAdvisorySeverity::Info,
                    title: Some("Preview".to_owned()),
                    text: "Supports extended thinking.".to_owned(),
                },
            ],
            resolved_model: None,
        },
    }
}

fn claude_opus() -> ModelDescriptor {
    ModelDescriptor {
        provider: ProviderId::new("claude"),
        id: ModelId::new("claude-opus-4-6"),
        display_name: "Opus 4.6".to_owned(),
        description: "Deepest reasoning model".to_owned(),
        is_default: false,
        availability: ModelAvailability::Available,
        options: vec![reasoning_option("high")],
        details: ModelDetails {
            price_category: Some(ModelPriceCategory::VeryHigh),
            context_window_tokens: Some(1_000_000),
            output_limit_tokens: Some(128_000),
            accepts_images: Some(true),
            prices: None,
            advisories: Vec::new(),
            resolved_model: None,
        },
    }
}

fn sample_catalog() -> ModelCatalog {
    ModelCatalog {
        providers: vec![
            ProviderModelCatalog {
                provider: ProviderId::new("claude"),
                display_name: "Claude".to_owned(),
                models: vec![claude_opus(), claude_sonnet()],
                status: ProviderCatalogStatus::Fresh,
                approval_posture: None,
                kind: None,
                capabilities: None,
            },
            ProviderModelCatalog {
                provider: ProviderId::new("codex"),
                display_name: "Codex".to_owned(),
                models: vec![ModelDescriptor {
                    provider: ProviderId::new("codex"),
                    id: ModelId::new("gpt-5.4"),
                    display_name: "GPT-5.4".to_owned(),
                    description: "Codex flagship".to_owned(),
                    is_default: true,
                    availability: ModelAvailability::Available,
                    options: vec![reasoning_option("medium")],
                    details: ModelDetails::default(),
                }],
                status: ProviderCatalogStatus::Unavailable {
                    reason: ProviderUnavailability::NotSignedIn,
                    message: "Not signed in to Codex".to_owned(),
                    fix: "Run `codex login` in a terminal.".to_owned(),
                },
                approval_posture: None,
                kind: None,
                capabilities: None,
            },
            ProviderModelCatalog {
                provider: ProviderId::new("copilot"),
                display_name: "Copilot".to_owned(),
                models: vec![ModelDescriptor {
                    provider: ProviderId::new("copilot"),
                    id: ModelId::new("auto"),
                    display_name: "Auto".to_owned(),
                    description: "Routes across models".to_owned(),
                    is_default: true,
                    availability: ModelAvailability::Available,
                    options: vec![routing_tier_option()],
                    details: ModelDetails::default(),
                }],
                status: ProviderCatalogStatus::Fresh,
                approval_posture: None,
                kind: None,
                capabilities: None,
            },
        ],
    }
}

#[test]
fn plain_words_read_every_provider_posture_from_schema_descriptors() {
    assert_eq!(
        posture_plain_words(&ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Default
        }),
        "Ask each time"
    );
    assert_eq!(
        posture_plain_words(&ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::AcceptEdits
        }),
        "Accept edits"
    );
    assert_eq!(
        posture_plain_words(&ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::DontAsk
        }),
        "Never ask"
    );
    assert_eq!(
        posture_plain_words(&ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::BypassPermissions
        }),
        "Allow everything"
    );
    assert_eq!(
        posture_plain_words(&ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Auto
        }),
        "Auto"
    );
    assert_eq!(
        posture_plain_words(&ApprovalPosture::Codex {
            approval_policy: CodexApprovalPolicy::OnRequest,
            sandbox_mode: CodexSandboxMode::WorkspaceWrite,
        }),
        "Ask when needed · Write in workspace"
    );
    assert_eq!(
        posture_plain_words(&ApprovalPosture::Copilot {
            permissions: CopilotPermissions::AllowAll
        }),
        "Allow everything"
    );
    assert_eq!(
        posture_plain_words(&ApprovalPosture::Unknown),
        UNKNOWN_POSTURE
    );
    assert_eq!(
        posture_plain_words(&ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Unknown
        }),
        UNKNOWN_POSTURE
    );
}

#[test]
fn picker_stages_edits_until_use_and_discards_on_close() {
    let mut picker = ModelPicker::default();
    picker.adopt_catalog(Origin::Local, sample_catalog());
    let current = claude_sonnet().default_agent_selection();
    let settings = EffectiveSettings::default();
    let session_posture = SessionApprovalPosture {
        value: ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Default,
        },
        pinned: false,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    };

    let _req = picker.open(
        Some(&current),
        Some(ProviderId::new("claude")),
        Some(session_posture.clone()),
        true,
    );
    assert!(picker.is_open());
    // Scoped to Claude alone in open Session.
    let providers: Vec<_> = picker
        .rows(Some(&current))
        .into_iter()
        .filter_map(|row| match row {
            ModelPickerRow::Provider { name, .. } => Some(name.to_owned()),
            _ => None,
        })
        .collect();
    assert_eq!(providers, vec!["Claude"]);

    // Step option and posture, then close -> nothing applied.
    assert!(picker.step_option(0, 1));
    assert!(picker.step_posture(0, 1, &settings));
    picker.close();
    assert!(!picker.is_open());

    // Open again: fresh staged state, change model + option + posture, then Use.
    let _req = picker.open(
        Some(&current),
        Some(ProviderId::new("claude")),
        Some(session_posture),
        true,
    );
    assert!(picker.select_model(&ProviderId::new("claude"), &ModelId::new("claude-opus-4-6")));
    assert!(picker.step_option(0, -1)); // high -> medium
    assert!(picker.choose_posture_override(ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::AcceptEdits
    }));

    let applied = picker.apply().expect("valid staged choice applies");
    assert!(!picker.is_open());
    let selection = applied.selection.expect("selection changed");
    assert_eq!(selection.model, ModelId::new("claude-opus-4-6"));
    assert_eq!(
        applied.posture,
        Some(UpdateApprovalPostureRequest {
            posture: Some(ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::AcceptEdits
            })
        })
    );
}

#[test]
fn unavailable_provider_models_cannot_be_selected_and_retry_row_is_present() {
    let mut picker = ModelPicker::default();
    picker.adopt_catalog(Origin::Local, sample_catalog());
    let _req = picker.open(None, None, None, false);

    // Codex is unavailable: its models are marked unavailable and refuse pointer select.
    assert!(!picker.select_model(&ProviderId::new("codex"), &ModelId::new("gpt-5.4")));
    let has_unavailable_row = picker.rows(None).iter().any(|row| {
        matches!(
            row,
            ModelPickerRow::Unavailable {
                name: "Codex",
                reason: ProviderUnavailability::NotSignedIn,
                fix: "Run `codex login` in a terminal.",
                ..
            }
        )
    });
    assert!(has_unavailable_row);
}

#[test]
fn unknown_posture_lists_known_values_with_none_ticked_over_update_notice() {
    let mut picker = ModelPicker::default();
    picker.adopt_catalog(Origin::Local, sample_catalog());
    let current = claude_sonnet().default_agent_selection();
    let settings = EffectiveSettings::default();
    let unknown_posture = SessionApprovalPosture {
        value: ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Unknown,
        },
        pinned: true,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    };

    let _req = picker.open(
        Some(&current),
        Some(ProviderId::new("claude")),
        Some(unknown_posture),
        true,
    );
    let section = picker
        .posture_section(&settings)
        .expect("Claude posture section");
    assert_eq!(section.unknown_notice, Some(UNKNOWN_POSTURE_UPDATE_NOTICE));
    assert_eq!(section.groups.len(), 1);
    assert_eq!(section.groups[0].rows.len(), 5);
    assert!(
        section.groups[0]
            .rows
            .iter()
            .all(|row| !row.overridden && !row.from_setting),
        "none of the known values are ticked or filled"
    );
    assert!(
        !section.groups[0]
            .follow_setting
            .as_ref()
            .expect("follow row")
            .active
    );

    // Pressing Use without picking a posture sends no posture update.
    let applied = picker.apply().expect("applies cleanly");
    assert_eq!(applied.posture, None);
}

#[test]
fn routing_tier_default_names_none_and_non_default_reads_in_summary() {
    let mut picker = ModelPicker::default();
    picker.adopt_catalog(Origin::Local, sample_catalog());
    let auto = AgentSelection {
        provider: ProviderId::new("copilot"),
        model: ModelId::new("auto"),
        options: Vec::new(),
    };
    let readings: Vec<_> = picker
        .selection_readings_on(&Origin::Local, &auto, true)
        .into_iter()
        .map(|r| r.text)
        .collect();
    assert_eq!(readings, vec!["Copilot", "Auto", "Standard"]);

    let _req = picker.open(Some(&auto), None, None, false);
    assert!(picker.step_option(0, 1)); // Standard -> High (hydrafusion)
    let applied = picker.apply().expect("applies");
    let chosen = applied.selection.expect("routing tier changed");
    assert_eq!(
        chosen.routing_tier().map(ToString::to_string).as_deref(),
        Some("hydrafusion")
    );
    let readings: Vec<_> = picker
        .selection_readings_on(&Origin::Local, &chosen, true)
        .into_iter()
        .map(|r| r.text)
        .collect();
    assert_eq!(readings, vec!["Copilot", "Auto", "High"]);
}

#[test]
fn composer_reading_tracks_next_turn_and_posture_application_states() {
    let mut model = ClientModel::new(Workspace::directory(fixtures::root().to_path_buf()));
    model
        .model_picker_mut()
        .adopt_catalog(Origin::Local, sample_catalog());

    let sonnet = claude_sonnet().default_agent_selection();
    let opus = claude_opus().default_agent_selection();
    let mut snapshot = fixtures::snapshot();
    snapshot.title = "Work".to_owned();
    snapshot.session.agent_selection = Some(opus.clone());
    snapshot.session.approval_posture = Some(SessionApprovalPosture {
        value: ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::AcceptEdits,
        },
        pinned: true,
        application: ApprovalPostureApplication::Applying,
        clamped: false,
    });
    snapshot.session.status = SessionStatus::Active;
    snapshot.session.working_since = Some(SessionTimestamp(1_000));
    snapshot.turns.push(Turn {
        id: TurnId::new(),
        prompt_id: None,
        compaction_requested: None,
        status: TurnStatus::Active,
        agent: Some(AgentIdentity {
            agent: AgentId::new("claude"),
            selection: sonnet.clone(),
        }),
        usage: None,
        cost: None,
        cost_basis: None,
        cost_details: None,
        model_shares: Vec::new(),
        last_output_at: None,
        started_at: Some(SessionTimestamp(1_000)),
        settled_at: None,
    });
    let reference = SessionReference::new(Origin::Local, snapshot.session.id);

    let _ = model.apply(ClientEvent::Reader(ReaderAct::OpenSession(
        reference,
        fixtures::moment(),
    )));
    let _ = model.apply(ClientEvent::SessionAttached {
        snapshot: Box::new(snapshot),
        moment: fixtures::moment(),
    });

    let reading = model.composer_agent_reading();
    assert!(reading.from_next_turn);
    assert_eq!(reading.posture_words.as_deref(), Some("Accept edits"));
    assert_eq!(reading.posture_status, Some(PostureStatus::Applying));
    // Working Indicator still names the Model the Turn began with (Sonnet 4.6).
    let indicator = model.working_indicator().expect("working indicator");
    assert_eq!(
        indicator.working_model(),
        Some(&ModelId::new("claude-sonnet-4-6"))
    );
}

#[test]
fn price_table_and_compact_count_match_tui_formatting() {
    assert_eq!(compact_count(999), "999");
    assert_eq!(compact_count(64_000), "64K");
    assert_eq!(compact_count(200_000), "200K");
    assert_eq!(compact_count(1_000_000), "1M");
    assert_eq!(
        plain_links("See [policy](https://example.test/policy)."),
        "See policy (https://example.test/policy)."
    );
    let table = price_table(&claude_sonnet().details).expect("price table");
    assert_eq!(table.heading, "USD per 1M tokens");
    assert!(table.tier_headers.is_empty());
    assert_eq!(table.rows[0].label, "Prompt limit");
    assert_eq!(table.rows[0].cells, vec!["200K"]);
    assert_eq!(table.rows[1].label, "Input");
    assert_eq!(table.rows[1].cells, vec!["3"]);
    assert_eq!(table.rows[2].label, "Output");
    assert_eq!(table.rows[2].cells, vec!["15"]);
}

#[test]
fn cycle_reasoning_effort_steps_and_wraps() {
    let sonnet = claude_sonnet();
    let current = sonnet.default_agent_selection(); // medium
    let ReasoningCycle::Advanced(next) = cycle_reasoning_effort(&sonnet, Some(&current)) else {
        panic!("should advance to high");
    };
    assert_eq!(
        next.options
            .iter()
            .find(|o| o.id == ModelOptionId::new("reasoning_effort"))
            .map(|o| &o.value),
        Some(&ModelOptionValue::Select {
            choice: ModelOptionChoiceId::new("high")
        })
    );
    let ReasoningCycle::Advanced(wrapped) = cycle_reasoning_effort(&sonnet, Some(&next)) else {
        panic!("should wrap to low");
    };
    assert_eq!(
        wrapped
            .options
            .iter()
            .find(|o| o.id == ModelOptionId::new("reasoning_effort"))
            .map(|o| &o.value),
        Some(&ModelOptionValue::Select {
            choice: ModelOptionChoiceId::new("low")
        })
    );
}

#[test]
fn step_posture_walks_every_row_both_directions_from_follow_setting_without_trapping() {
    let settings = EffectiveSettings::default();
    let claude_modes = [
        ClaudePermissionMode::Default,
        ClaudePermissionMode::AcceptEdits,
        ClaudePermissionMode::DontAsk,
        ClaudePermissionMode::BypassPermissions,
        ClaudePermissionMode::Auto,
    ];

    // Forward (+1) from FollowSetting: FollowSetting -> Default -> AcceptEdits -> DontAsk -> BypassPermissions -> Auto -> FollowSetting.
    let mut picker = ModelPicker::default();
    picker.adopt_catalog(Origin::Local, sample_catalog());
    let current = claude_sonnet().default_agent_selection();
    let session_posture = SessionApprovalPosture {
        value: ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Default,
        },
        pinned: false,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    };
    let _ = picker.open(
        Some(&current),
        Some(ProviderId::new("claude")),
        Some(session_posture),
        true,
    );

    for expected_mode in claude_modes {
        assert!(picker.step_posture(0, 1, &settings));
        let section = picker.posture_section(&settings).expect("posture section");
        let group = &section.groups[0];
        let overridden: Vec<_> = group
            .rows
            .iter()
            .filter(|r| r.overridden)
            .map(|r| r.value.clone())
            .collect();
        assert_eq!(
            overridden,
            vec![ApprovalPosture::Claude {
                permission_mode: expected_mode
            }]
        );
        assert!(!group.follow_setting.as_ref().expect("follow").active);
    }
    // One more +1 wraps back to FollowSetting.
    assert!(picker.step_posture(0, 1, &settings));
    let section = picker.posture_section(&settings).expect("posture section");
    assert!(
        section.groups[0]
            .follow_setting
            .as_ref()
            .expect("follow")
            .active
    );
    assert!(section.groups[0].rows.iter().all(|r| !r.overridden));

    // Backward (-1) from FollowSetting: FollowSetting -> Auto -> BypassPermissions -> DontAsk -> AcceptEdits -> Default -> FollowSetting.
    for expected_mode in claude_modes.into_iter().rev() {
        assert!(picker.step_posture(0, -1, &settings));
        let section = picker.posture_section(&settings).expect("posture section");
        let group = &section.groups[0];
        let overridden: Vec<_> = group
            .rows
            .iter()
            .filter(|r| r.overridden)
            .map(|r| r.value.clone())
            .collect();
        assert_eq!(
            overridden,
            vec![ApprovalPosture::Claude {
                permission_mode: expected_mode
            }]
        );
        assert!(!group.follow_setting.as_ref().expect("follow").active);
    }
    assert!(picker.step_posture(0, -1, &settings));
    let section = picker.posture_section(&settings).expect("posture section");
    assert!(
        section.groups[0]
            .follow_setting
            .as_ref()
            .expect("follow")
            .active
    );

    // Codex: dimension 0 (Approval policy, no follow row) starts from setting (OnRequest) and steps cleanly;
    // dimension 1 (Sandbox, with follow row) starts at FollowSetting and steps both -1 and +1 without trapping.
    let mut codex_catalog = sample_catalog();
    for p in &mut codex_catalog.providers {
        if p.provider == ProviderId::new("codex") {
            p.status = ProviderCatalogStatus::Fresh;
        }
    }
    let mut codex_picker = ModelPicker::default();
    codex_picker.adopt_catalog(Origin::Local, codex_catalog);
    let codex_sel = AgentSelection {
        provider: ProviderId::new("codex"),
        model: ModelId::new("gpt-5.4"),
        options: Vec::new(),
    };
    let codex_posture = SessionApprovalPosture {
        value: ApprovalPosture::Codex {
            approval_policy: CodexApprovalPolicy::OnRequest,
            sandbox_mode: CodexSandboxMode::WorkspaceWrite,
        },
        pinned: false,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    };
    let _ = codex_picker.open(
        Some(&codex_sel),
        Some(ProviderId::new("codex")),
        Some(codex_posture.clone()),
        true,
    );
    // Dimension 1 (-1 from FollowSetting) lands on DangerFullAccess, NOT stuck on FollowSetting.
    assert!(codex_picker.step_posture(1, -1, &settings));
    let applied = codex_picker.apply().expect("applies codex override");
    assert_eq!(
        applied.posture,
        Some(UpdateApprovalPostureRequest {
            posture: Some(ApprovalPosture::Codex {
                approval_policy: CodexApprovalPolicy::OnRequest,
                sandbox_mode: CodexSandboxMode::DangerFullAccess,
            }),
        })
    );
    // Re-open and step dimension 0 (-1 from setting OnRequest -> Untrusted).
    let _ = codex_picker.open(
        Some(&codex_sel),
        Some(ProviderId::new("codex")),
        Some(codex_posture),
        true,
    );
    assert!(codex_picker.step_posture(0, -1, &settings));
    let applied = codex_picker.apply().expect("applies codex policy override");
    assert_eq!(
        applied.posture,
        Some(UpdateApprovalPostureRequest {
            posture: Some(ApprovalPosture::Codex {
                approval_policy: CodexApprovalPolicy::Untrusted,
                sandbox_mode: CodexSandboxMode::WorkspaceWrite,
            }),
        })
    );
}

#[test]
fn stale_provider_keeps_cached_models_selectable_and_focus_skips_unavailable_default() {
    // 1. Stale provider: cached models remain selectable & pressable alongside Retry row.
    let mut picker = ModelPicker::default();
    let mut catalog = sample_catalog();
    let claude = catalog
        .providers
        .iter_mut()
        .find(|p| p.provider == ProviderId::new("claude"))
        .unwrap();
    claude.status = ProviderCatalogStatus::Stale {
        message: "refresh timed out".to_owned(),
    };
    picker.adopt_catalog(Origin::Local, catalog);
    let _ = picker.open(None, None, None, false);

    let rows = picker.rows(None);
    let sonnet_row = rows.iter().find_map(|row| match row {
        ModelPickerRow::Model {
            model, unavailable, ..
        } if model.id == ModelId::new("claude-sonnet-4-6") => Some(*unavailable),
        _ => None,
    });
    assert_eq!(
        sonnet_row,
        Some(false),
        "cached model under Stale provider stays available"
    );
    assert!(
        rows.iter().any(|row| matches!(
            row,
            ModelPickerRow::Error { provider, .. } if **provider == ProviderId::new("claude")
        )),
        "Stale provider still shows its Retry row"
    );
    assert!(picker.select_model(&ProviderId::new("claude"), &ModelId::new("claude-opus-4-6")));
    assert!(picker.can_apply());
    picker.close();

    // 2. First listed provider is Unavailable with an `is_default` model, while Copilot is Fresh.
    // Opening with `current == None` must skip the unavailable default and focus Copilot's available default.
    let mut catalog2 = sample_catalog();
    for p in &mut catalog2.providers {
        if p.provider == ProviderId::new("claude") {
            p.status = ProviderCatalogStatus::Unavailable {
                reason: ProviderUnavailability::NotSignedIn,
                message: "claude missing".to_owned(),
                fix: "Install Claude".to_owned(),
            };
        }
    }
    let mut picker2 = ModelPicker::default();
    picker2.adopt_catalog(Origin::Local, catalog2);
    let _ = picker2.open(None, None, None, false);
    assert_eq!(
        picker2.focused_model().map(|m| m.provider.as_str()),
        Some("copilot"),
        "focus skips unavailable default model to highlight a healthy provider's default"
    );
    assert!(picker2.can_apply());
}

#[test]
fn remote_pinned_session_reads_setting_posture_from_catalog() {
    let remote = Origin::Remote("studio".to_owned());
    let mut catalog = sample_catalog();
    for p in &mut catalog.providers {
        if p.provider == ProviderId::new("claude") {
            p.approval_posture = Some(ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::DontAsk,
            });
        }
    }
    let mut picker = ModelPicker::default();
    picker.look_at(remote.clone());
    picker.adopt_catalog(remote, catalog);

    let current = claude_sonnet().default_agent_selection();
    let pinned_posture = SessionApprovalPosture {
        value: ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::AcceptEdits,
        },
        pinned: true,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    };
    let _ = picker.open(
        Some(&current),
        Some(ProviderId::new("claude")),
        Some(pinned_posture),
        true,
    );

    // Local EffectiveSettings has Claude::Default, but the Remote catalog reports Claude::DontAsk.
    let local_settings = EffectiveSettings::default();
    let section = picker
        .posture_section(&local_settings)
        .expect("posture section");
    let group = &section.groups[0];
    let follow = group.follow_setting.as_ref().expect("follow row");
    assert_eq!(
        follow.setting_words.as_deref(),
        Some(
            posture_plain_words(&ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::DontAsk,
            })
            .as_str()
        )
    );
    // Switching back to "Follow Claude setting" ticks DontAsk (the Remote's Setting, not local Default).
    assert!(picker.choose_posture_follow_setting());
    let section = picker
        .posture_section(&local_settings)
        .expect("posture section after follow");
    let dont_ask_row = section.groups[0]
        .rows
        .iter()
        .find(|r| {
            r.value
                == ApprovalPosture::Claude {
                    permission_mode: ClaudePermissionMode::DontAsk,
                }
        })
        .expect("DontAsk row");
    assert!(
        dont_ask_row.from_setting,
        "Remote's Setting posture from catalog gets the tick when following setting"
    );
}

#[test]
fn open_session_can_apply_posture_alone_without_selected_model() {
    let mut picker = ModelPicker::default();
    // No catalog adopted yet (still loading) — no Model is selected.
    let current = claude_sonnet().default_agent_selection();
    let session_posture = SessionApprovalPosture {
        value: ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Default,
        },
        pinned: false,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    };
    let _ = picker.open(
        Some(&current),
        Some(ProviderId::new("claude")),
        Some(session_posture),
        true,
    );
    assert!(picker.focused_model().is_none());
    assert!(
        !picker.can_apply(),
        "nothing to apply before posture or model changes"
    );

    assert!(picker.choose_posture_override(ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::AcceptEdits,
    }));
    assert!(
        picker.can_apply(),
        "Use enables once a posture change is staged in an open Session"
    );
    let applied = picker.apply().expect("applies posture alone");
    assert_eq!(applied.selection, None);
    assert_eq!(
        applied.posture,
        Some(UpdateApprovalPostureRequest {
            posture: Some(ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::AcceptEdits,
            }),
        })
    );
}

fn codex_model() -> ModelDescriptor {
    ModelDescriptor {
        provider: ProviderId::new("codex"),
        id: ModelId::new("gpt-5.4"),
        display_name: "GPT-5.4".to_owned(),
        description: "Codex flagship".to_owned(),
        is_default: true,
        availability: ModelAvailability::Available,
        options: vec![reasoning_option("medium")],
        details: ModelDetails::default(),
    }
}

fn copilot_auto() -> ModelDescriptor {
    ModelDescriptor {
        provider: ProviderId::new("copilot"),
        id: ModelId::new("auto"),
        display_name: "Auto".to_owned(),
        description: "Routes across models".to_owned(),
        is_default: true,
        availability: ModelAvailability::Available,
        options: vec![routing_tier_option()],
        details: ModelDetails::default(),
    }
}

fn fresh_all_providers_catalog(
    claude_posture: Option<ApprovalPosture>,
    codex_posture: Option<ApprovalPosture>,
    copilot_posture: Option<ApprovalPosture>,
) -> ModelCatalog {
    ModelCatalog {
        providers: vec![
            ProviderModelCatalog {
                provider: ProviderId::new("claude"),
                display_name: "Claude".to_owned(),
                models: vec![claude_sonnet(), claude_opus()],
                status: ProviderCatalogStatus::Fresh,
                approval_posture: claude_posture,
                kind: None,
                capabilities: None,
            },
            ProviderModelCatalog {
                provider: ProviderId::new("codex"),
                display_name: "Codex".to_owned(),
                models: vec![codex_model()],
                status: ProviderCatalogStatus::Fresh,
                approval_posture: codex_posture,
                kind: None,
                capabilities: None,
            },
            ProviderModelCatalog {
                provider: ProviderId::new("copilot"),
                display_name: "Copilot".to_owned(),
                models: vec![copilot_auto()],
                status: ProviderCatalogStatus::Fresh,
                approval_posture: copilot_posture,
                kind: None,
                capabilities: None,
            },
        ],
    }
}

#[test]
fn landing_picking_setting_value_still_pins_and_follow_row_sends_nothing() {
    let settings = EffectiveSettings::default();
    let catalog = fresh_all_providers_catalog(
        Some(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Default,
        }),
        Some(ApprovalPosture::Codex {
            approval_policy: CodexApprovalPolicy::OnRequest,
            sandbox_mode: CodexSandboxMode::WorkspaceWrite,
        }),
        Some(ApprovalPosture::Copilot {
            permissions: CopilotPermissions::Ask,
        }),
    );

    // 1. Claude: Setting gives Default ("Ask each time"); picking Default still pins it!
    let mut model = ClientModel::new(Workspace::directory(fixtures::root().to_path_buf()));
    model
        .model_picker_mut()
        .adopt_catalog(Origin::Local, catalog.clone());
    let claude_sel = claude_sonnet().default_agent_selection();
    let _ = fixtures::act(
        &mut model,
        ReaderAct::ChooseAgentSelection(claude_sel.clone()),
    );

    let current_posture = model.landing_approval_posture();
    let _ = model
        .model_picker_mut()
        .open_landing(Some(&claude_sel), current_posture);
    let section = model
        .model_picker()
        .posture_section(&settings)
        .expect("Claude posture section on Landing");
    let default_posture = ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::Default,
    };
    assert!(section.groups[0].rows[0].from_setting);
    assert!(!section.groups[0].rows[0].overridden);
    assert!(section.groups[0].follow_setting.as_ref().unwrap().active);

    // Pick the very value the Setting gives.
    assert!(
        model
            .model_picker_mut()
            .choose_posture_override(default_posture.clone())
    );
    let section = model.model_picker().posture_section(&settings).unwrap();
    assert!(section.groups[0].rows[0].overridden);
    assert!(!section.groups[0].rows[0].from_setting);
    assert!(!section.groups[0].follow_setting.as_ref().unwrap().active);

    let applied = model.model_picker_mut().apply().expect("Use succeeds");
    assert_eq!(applied.selection, None);
    assert_eq!(applied.posture, None);
    assert_eq!(
        applied.landing_posture,
        Some(LandingPostureChange::Override(default_posture.clone()))
    );
    model.set_landing_approval_posture(
        applied
            .landing_posture
            .and_then(LandingPostureChange::into_override),
    );
    assert_eq!(
        model.landing_approval_posture(),
        Some(default_posture.clone())
    );

    // Submitting sends approval_posture: Some(default_posture).
    fixtures::write(&mut model, "Pin default");
    let submitted = fixtures::submit(&mut model, shaman_protocol::PromptDelivery::Steer);
    let crate::entrance::ClientTransition::CreateSession { attempt, request } =
        submitted.transition
    else {
        panic!("expected CreateSession");
    };
    assert_eq!(request.approval_posture, Some(default_posture.clone()));

    // Settle the first attempt as refused, return to Landing (keeping the pinned override),
    // then pick "Follow Claude setting" -> sends None.
    let _ = fixtures::apply(
        &mut model,
        ClientEvent::SessionCreationFailed {
            attempt,
            prompt_id: request.prompt.id,
            code: None,
            error: "refused for test".to_owned(),
        },
    );
    let _ = fixtures::open_landing(&mut model);
    assert_eq!(model.landing_approval_posture(), Some(default_posture));
    let current_posture = model.landing_approval_posture();
    let _ = model
        .model_picker_mut()
        .open_landing(Some(&claude_sel), current_posture);
    assert!(model.model_picker_mut().choose_posture_follow_setting());
    let applied = model.model_picker_mut().apply().expect("Use succeeds");
    assert_eq!(
        applied.landing_posture,
        Some(LandingPostureChange::FollowSetting)
    );
    model.set_landing_approval_posture(
        applied
            .landing_posture
            .and_then(LandingPostureChange::into_override),
    );
    assert_eq!(model.landing_approval_posture(), None);

    fixtures::write(&mut model, "Follow setting");
    let submitted = fixtures::submit(&mut model, shaman_protocol::PromptDelivery::Steer);
    let crate::entrance::ClientTransition::CreateSession { request, .. } = submitted.transition
    else {
        panic!("expected CreateSession");
    };
    assert_eq!(request.approval_posture, None);

    // 2. Codex: picking OnRequest (Setting's own policy) pins OnRequest + WorkspaceWrite.
    let mut picker = ModelPicker::default();
    picker.adopt_catalog(Origin::Local, catalog.clone());
    let codex_sel = codex_model().default_agent_selection();
    let _ = picker.open_landing(Some(&codex_sel), None);
    let codex_default = ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::OnRequest,
        sandbox_mode: CodexSandboxMode::WorkspaceWrite,
    };
    assert!(picker.choose_posture_override(codex_default.clone()));
    let applied = picker.apply().expect("Codex Use");
    assert_eq!(
        applied.landing_posture,
        Some(LandingPostureChange::Override(codex_default))
    );

    // 3. Copilot: picking Ask (Setting's own value) pins Ask; follow clears it.
    let copilot_sel = copilot_auto().default_agent_selection();
    let _ = picker.open_landing(Some(&copilot_sel), None);
    let copilot_default = ApprovalPosture::Copilot {
        permissions: CopilotPermissions::Ask,
    };
    assert!(picker.choose_posture_override(copilot_default.clone()));
    let applied = picker.apply().expect("Copilot Use");
    assert_eq!(
        applied.landing_posture,
        Some(LandingPostureChange::Override(copilot_default.clone()))
    );

    let _ = picker.open_landing(Some(&copilot_sel), Some(copilot_default));
    assert!(picker.choose_posture_follow_setting());
    let applied = picker.apply().expect("Copilot follow");
    assert_eq!(
        applied.landing_posture,
        Some(LandingPostureChange::FollowSetting)
    );
}

#[test]
fn landing_provider_change_carries_nothing_across_and_open_picker_remembers_per_provider() {
    let settings = EffectiveSettings::default();
    let catalog = fresh_all_providers_catalog(
        Some(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Default,
        }),
        Some(ApprovalPosture::Codex {
            approval_policy: CodexApprovalPolicy::OnRequest,
            sandbox_mode: CodexSandboxMode::WorkspaceWrite,
        }),
        Some(ApprovalPosture::Copilot {
            permissions: CopilotPermissions::Ask,
        }),
    );

    let claude_sel = claude_sonnet().default_agent_selection();
    let codex_sel = codex_model().default_agent_selection();
    let accept_edits = ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::AcceptEdits,
    };
    let codex_never = ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Never,
        sandbox_mode: CodexSandboxMode::WorkspaceWrite,
    };
    let copilot_allow_all = ApprovalPosture::Copilot {
        permissions: CopilotPermissions::AllowAll,
    };

    let mut picker = ModelPicker::default();
    picker.adopt_catalog(Origin::Local, catalog.clone());
    // Open on Claude with AcceptEdits already pinned on the Landing.
    let _ = picker.open_landing(Some(&claude_sel), Some(accept_edits.clone()));
    let claude_sec = picker.posture_section(&settings).unwrap();
    assert!(
        claude_sec.groups[0]
            .rows
            .iter()
            .any(|r| r.value == accept_edits && r.overridden)
    );

    // Flip to Codex: nothing carried across (Codex follows Setting).
    assert!(picker.select_model(&ProviderId::new("codex"), &ModelId::new("gpt-5.4")));
    let codex_sec = picker.posture_section(&settings).unwrap();
    assert!(codex_sec.groups[1].follow_setting.as_ref().unwrap().active);
    assert!(
        codex_sec
            .groups
            .iter()
            .flat_map(|g| &g.rows)
            .all(|r| !r.overridden)
    );

    // Stage Never for Codex, then flip to Copilot and stage AllowAll.
    assert!(picker.choose_posture_override(codex_never.clone()));
    assert!(picker.select_model(&ProviderId::new("copilot"), &ModelId::new("auto")));
    let copilot_sec = picker.posture_section(&settings).unwrap();
    assert!(
        copilot_sec.groups[0]
            .follow_setting
            .as_ref()
            .unwrap()
            .active
    );
    assert!(picker.choose_posture_override(copilot_allow_all));

    // Flip back to Claude, then Codex, then Copilot: each remembers its staged pick!
    assert!(picker.select_model(
        &ProviderId::new("claude"),
        &ModelId::new("claude-sonnet-4-6")
    ));
    let claude_back = picker.posture_section(&settings).unwrap();
    assert!(
        claude_back.groups[0]
            .rows
            .iter()
            .any(|r| r.value == accept_edits && r.overridden)
    );

    assert!(picker.select_model(&ProviderId::new("codex"), &ModelId::new("gpt-5.4")));
    let codex_back = picker.posture_section(&settings).unwrap();
    assert!(codex_back.groups[0].rows.iter().any(|r| {
        matches!(
            r.value,
            ApprovalPosture::Codex {
                approval_policy: CodexApprovalPolicy::Never,
                ..
            }
        ) && r.overridden
    }));

    // Press "Use" on Codex -> only Codex's override applies!
    let applied = picker.apply().expect("Use on Codex");
    assert_eq!(applied.selection, Some(codex_sel.clone()));
    assert_eq!(
        applied.landing_posture,
        Some(LandingPostureChange::Override(codex_never))
    );

    // Switch Provider from Claude (with override) to Codex (untouched, following Setting) -> clears override!
    let _ = picker.open_landing(Some(&claude_sel), Some(accept_edits.clone()));
    assert!(picker.select_model(&ProviderId::new("codex"), &ModelId::new("gpt-5.4")));
    let applied = picker.apply().expect("Use on Codex without posture pick");
    assert_eq!(applied.selection, Some(codex_sel.clone()));
    assert_eq!(
        applied.landing_posture,
        Some(LandingPostureChange::FollowSetting),
        "switching Provider without picking a posture clears the previous Provider's override"
    );

    // Direct ChooseAgentSelection changing Provider on ClientModel also clears the override.
    let mut model = ClientModel::new(Workspace::directory(fixtures::root().to_path_buf()));
    let _ = fixtures::act(&mut model, ReaderAct::ChooseAgentSelection(claude_sel));
    model.set_landing_approval_posture(Some(accept_edits.clone()));
    assert_eq!(model.landing_approval_posture(), Some(accept_edits));
    let _ = fixtures::act(&mut model, ReaderAct::ChooseAgentSelection(codex_sel));
    assert_eq!(
        model.landing_approval_posture(),
        None,
        "Provider change on Landing carries nothing across"
    );
}

#[test]
fn landing_posture_lifecycle_across_location_landing_rename_quit_and_creation() {
    use shaman_protocol::{
        ExecutionDirectory, ExecutionDirectoryStatus, PromptDelivery, PromptOrder, Remote,
        RemoteStatus, ResolvedWorkspace,
    };

    let catalog = fresh_all_providers_catalog(
        Some(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Default,
        }),
        None,
        None,
    );
    let studio_catalog = fresh_all_providers_catalog(
        Some(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::DontAsk,
        }),
        None,
        None,
    );

    let mut model = ClientModel::new(Workspace::directory(fixtures::root().to_path_buf()));
    let claude_sel = claude_sonnet().default_agent_selection();
    model
        .model_picker_mut()
        .adopt_catalog(Origin::Local, catalog);
    let _ = fixtures::act(
        &mut model,
        ReaderAct::ChooseAgentSelection(claude_sel.clone()),
    );

    // Pair Remote "studio" and deliver its catalog.
    let _ = fixtures::apply(
        &mut model,
        ClientEvent::Lifecycle {
            event: Box::new(crate::events::ManagedEvent::Remotes(vec![Remote {
                edit_revision: Default::default(),
                name: "studio".to_owned(),
                fingerprint: "fp-studio".to_owned(),
                ways: Vec::new(),
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            }])),
            moment: fixtures::moment(),
        },
    );
    model
        .model_picker_mut()
        .adopt_catalog(fixtures::studio(), studio_catalog);

    let accept_edits = ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::AcceptEdits,
    };
    let bypass = ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::BypassPermissions,
    };
    model.set_landing_approval_posture(Some(accept_edits.clone()));

    // 1. Changing Workspace, Worktree, and subdirectory keeps the choice!
    let ws_b = fixtures::root().join("repo-b");
    let wt_path = ws_b.join("worktree-1");
    let sub_path = wt_path.join("crates").join("app");
    for (ws, dir) in [
        (ws_b.clone(), ws_b.clone()),
        (ws_b.clone(), wt_path.clone()),
        (ws_b.clone(), sub_path.clone()),
    ] {
        let resolved = ResolvedWorkspace {
            workspace: Workspace::directory(ws),
            execution_directory: Some(ExecutionDirectory { path: dir }),
            execution_status: ExecutionDirectoryStatus::Available,
            checkout: None,
            checkouts: Vec::new(),
        };
        let _ = model.adopt_landing(resolved);
        assert_eq!(
            model.landing_approval_posture(),
            Some(accept_edits.clone()),
            "changing Workspace/Worktree/subdirectory keeps Landing posture"
        );
    }

    // 2. Moving the Landing to studio shows studio's own Landing (None, reading
    //    studio's Setting).
    let _ = fixtures::act(&mut model, ReaderAct::MoveLanding(fixtures::studio()));
    let _ = fixtures::act(
        &mut model,
        ReaderAct::ChooseAgentSelection(claude_sel.clone()),
    );
    assert_eq!(model.landing_approval_posture(), None);
    assert_eq!(
        model.composer_agent_reading().posture_words.as_deref(),
        Some("Never ask"),
        "studio's Landing follows studio's Setting from its catalog"
    );
    model.set_landing_approval_posture(Some(bypass.clone()));
    assert_eq!(
        model.composer_agent_reading().posture_words.as_deref(),
        Some("Allow everything")
    );

    // Renaming studio -> lab preserves its Landing posture!
    let _ = fixtures::apply(
        &mut model,
        ClientEvent::Lifecycle {
            event: Box::new(crate::events::ManagedEvent::Remotes(vec![Remote {
                edit_revision: Default::default(),
                name: "lab".to_owned(),
                fingerprint: "fp-studio".to_owned(),
                ways: Vec::new(),
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            }])),
            moment: fixtures::moment(),
        },
    );
    assert_eq!(model.landing_origin(), &Origin::Remote("lab".to_owned()));
    assert_eq!(model.landing_approval_posture(), Some(bypass.clone()));

    // Turning back to Local restores Local's AcceptEdits!
    let _ = fixtures::act(&mut model, ReaderAct::MoveLanding(Origin::Local));
    assert_eq!(model.landing_approval_posture(), Some(accept_edits.clone()));

    // Turning back to lab restores lab's BypassPermissions!
    let _ = fixtures::act(
        &mut model,
        ReaderAct::MoveLanding(Origin::Remote("lab".to_owned())),
    );
    assert_eq!(model.landing_approval_posture(), Some(bypass.clone()));

    // Unreachable Remote auto-retry preserves approval_posture!
    fixtures::write(&mut model, "Run on lab");
    let submitted = fixtures::submit(&mut model, PromptDelivery::Steer);
    let crate::entrance::ClientTransition::CreateSession { request, .. } = submitted.transition
    else {
        panic!("expected CreateSession on lab");
    };
    assert_eq!(request.approval_posture, Some(bypass.clone()));
    // lab stops answering mid-creation, then recovers -> auto-retry resends the exact same posture!
    let lab = Origin::Remote("lab".to_owned());
    let _ = fixtures::apply(
        &mut model,
        ClientEvent::Catalog {
            origin: lab.clone(),
            event: Box::new(crate::events::ManagedEvent::Recovering(
                fixtures::recovering(1),
            )),
            moment: fixtures::moment(),
        },
    );
    let recovered = fixtures::apply(
        &mut model,
        ClientEvent::Catalog {
            origin: lab.clone(),
            event: Box::new(crate::events::ManagedEvent::RemoteRecovered),
            moment: fixtures::moment(),
        },
    );
    let crate::entrance::ClientTransition::CreateSession {
        request: retried_req,
        ..
    } = recovered.transition
    else {
        panic!("expected automatic retry CreateSession on lab recovery");
    };
    assert_eq!(retried_req.approval_posture, Some(bypass.clone()));
    assert_eq!(retried_req.prompt.text, "Run on lab");

    // Back to Local: Worktree preparation carries approval_posture into CreateSessionRequest,
    // NOT spent until SessionCreated!
    let _ = fixtures::act(&mut model, ReaderAct::MoveLanding(Origin::Local));
    assert_eq!(model.landing_approval_posture(), Some(accept_edits.clone()));
    let intent = fixtures::intent();
    model.landing_mut().set_new_worktree(Some(intent.clone()));
    fixtures::write(&mut model, "Work in new worktree");
    let prep = fixtures::submit_preparing(&mut model);
    let crate::entrance::ClientTransition::PrepareCheckout {
        attempt,
        prompt_id,
        request: prep_req,
    } = prep.transition
    else {
        panic!("expected PrepareCheckout");
    };
    // Provisional Session names the chosen posture and is NOT interactive.
    let prov_reading = model.composer_agent_reading();
    assert_eq!(prov_reading.posture_words.as_deref(), Some("Accept edits"));
    assert!(!prov_reading.interactive);
    // Not spent yet!
    assert_eq!(model.landing_approval_posture(), Some(accept_edits.clone()));

    let prepared = fixtures::apply(
        &mut model,
        ClientEvent::CheckoutPrepared {
            attempt,
            prompt_id,
            prepared: crate::submission::Prepared {
                id: prep_req.id,
                destination: ExecutionDirectory {
                    path: fixtures::root().join("prepared-wt"),
                },
                ready: true,
            },
            error: None,
        },
    );
    let crate::entrance::ClientTransition::CreateSession {
        request: wt_req, ..
    } = prepared.transition
    else {
        panic!("expected CreateSession after PrepareCheckout");
    };
    assert_eq!(wt_req.approval_posture, Some(accept_edits.clone()));
    // Still NOT spent until Server answers with SessionCreated!
    assert_eq!(model.landing_approval_posture(), Some(accept_edits.clone()));

    // Server answers with SessionCreated -> Local's Landing posture is NOW spent!
    let mut created = fixtures::snapshot();
    created.prompts.push(shaman_protocol::Prompt {
        id: prompt_id,
        text: "Work in new worktree".to_owned(),
        delivery: PromptDelivery::Steer,
        status: shaman_protocol::PromptStatus::Delivered,
        admission_order: PromptOrder(1),
        taken: None,
        refused_in: None,
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        author: None,
        withdrawal: None,
    });
    created.session.approval_posture = Some(SessionApprovalPosture {
        value: accept_edits,
        pinned: true,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    });
    let _ = fixtures::apply(
        &mut model,
        ClientEvent::SessionCreated {
            snapshot: Box::new(created),
            moment: fixtures::moment(),
        },
    );
    assert_eq!(
        model.landing_approval_posture(),
        None,
        "Local Landing posture is spent once Server answers with the Session"
    );

    // Meanwhile lab's own Landing override was NOT touched!
    let _ = fixtures::act(&mut model, ReaderAct::MoveLanding(lab));
    assert_eq!(model.landing_approval_posture(), Some(bypass));

    // Quitting drops it: a fresh ClientModel has no Landing posture override.
    let fresh = ClientModel::new(Workspace::directory(fixtures::root().to_path_buf()));
    assert_eq!(fresh.landing_approval_posture(), None);
}

#[test]
fn landing_posture_refusal_retry_and_leaving_failed_provisional() {
    let mut model = ClientModel::new(Workspace::directory(fixtures::root().to_path_buf()));
    let claude_sel = claude_sonnet().default_agent_selection();
    let _ = fixtures::act(&mut model, ReaderAct::ChooseAgentSelection(claude_sel));
    let accept_edits = ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::AcceptEdits,
    };
    model.set_landing_approval_posture(Some(accept_edits.clone()));

    fixtures::write(&mut model, "Ship release");
    let submitted = fixtures::submit(&mut model, shaman_protocol::PromptDelivery::Steer);
    let crate::entrance::ClientTransition::CreateSession { attempt, request } =
        submitted.transition
    else {
        panic!("expected CreateSession");
    };
    let prompt_id = request.prompt.id;
    assert_eq!(request.approval_posture, Some(accept_edits.clone()));

    // Server refuses the posture.
    let _ = fixtures::apply(
        &mut model,
        ClientEvent::SessionCreationFailed {
            attempt,
            prompt_id,
            code: Some(shaman_protocol::SessionErrorCode::ServerTooOld),
            error: "studio cannot begin a session under an approval posture yet; update Shaman on studio".to_owned(),
        },
    );
    let claim = model
        .provisional()
        .expect("Provisional Session stays in view");
    assert!(claim.refused());
    assert_eq!(claim.approval_posture(), Some(accept_edits.clone()));
    assert_eq!(model.landing_approval_posture(), Some(accept_edits.clone()));

    // Retry sends the EXACT same Prompt and posture!
    let retried = fixtures::act(
        &mut model,
        ReaderAct::RetryClaim {
            landing: fixtures::landing(),
        },
    );
    let crate::entrance::ClientTransition::CreateSession {
        attempt: attempt2,
        request: req2,
    } = retried.transition
    else {
        panic!("expected retried CreateSession");
    };
    assert_eq!(req2.prompt.id, prompt_id);
    assert_eq!(req2.prompt.text, "Ship release");
    assert_eq!(req2.approval_posture, Some(accept_edits.clone()));

    // Refuse again, then leave the failed view -> draft and posture both stay on Landing!
    let _ = fixtures::apply(
        &mut model,
        ClientEvent::SessionCreationFailed {
            attempt: attempt2,
            prompt_id,
            code: Some(shaman_protocol::SessionErrorCode::ServerTooOld),
            error: "studio cannot begin a session under an approval posture yet; update Shaman on studio".to_owned(),
        },
    );
    let _ = fixtures::open_landing(&mut model);
    assert!(model.provisional().is_none());
    assert_eq!(
        model.drafts().text(&crate::draft::DraftKey::Landing),
        "Ship release"
    );
    assert_eq!(model.landing_approval_posture(), Some(accept_edits));
}

#[test]
fn landing_unmaterializable_other_provider_model_cannot_commit_or_wipe_posture() {
    let mut catalog = fresh_all_providers_catalog(
        Some(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Default,
        }),
        Some(ApprovalPosture::Codex {
            approval_policy: CodexApprovalPolicy::OnRequest,
            sandbox_mode: CodexSandboxMode::WorkspaceWrite,
        }),
        None,
    );
    // Give Codex's Model an enum option with no available choices so it can be
    // focused in the list, yet `materialize_agent_selection` fails (`!can_apply_focused_model()`).
    for provider in &mut catalog.providers {
        if provider.provider == ProviderId::new("codex") {
            for model in &mut provider.models {
                model.options = vec![ModelOptionDescriptor {
                    id: ModelOptionId::new("reasoning"),
                    label: "Reasoning".to_owned(),
                    description: None,
                    role: ModelOptionRole::ReasoningEffort,
                    kind: ModelOptionKind::Select {
                        choices: vec![ModelOptionChoice {
                            id: ModelOptionChoiceId::new("high"),
                            label: "High".to_owned(),
                            description: None,
                            availability: ModelAvailability::Unavailable,
                        }],
                        default: ModelOptionChoiceId::new("high"),
                    },
                }];
            }
        }
    }

    let claude_sel = claude_sonnet().default_agent_selection();
    let claude_override = ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::AcceptEdits,
    };
    let mut picker = ModelPicker::default();
    picker.adopt_catalog(Origin::Local, catalog);
    let _ = picker.open_landing(Some(&claude_sel), Some(claude_override));

    // Focus the unmaterializable Codex model and even stage a Codex posture override.
    assert!(picker.select_model(&ProviderId::new("codex"), &ModelId::new("gpt-5.4")));
    assert_eq!(
        picker.focused_model().map(|m| &m.provider),
        Some(&ProviderId::new("codex"))
    );
    assert!(
        !picker.can_apply(),
        "unmaterializable Codex model cannot wipe Claude's override"
    );
    let _ = picker.choose_posture_override(ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Never,
        sandbox_mode: CodexSandboxMode::WorkspaceWrite,
    });
    assert!(
        !picker.can_apply(),
        "staging a posture on an unmaterializable other-Provider Model must not enable Use"
    );
    assert_eq!(picker.apply(), None);
}

#[test]
fn adopt_catalog_while_picker_is_open_focuses_and_stages_model() {
    let mut picker = ModelPicker::default();
    let claude_sel = claude_sonnet().default_agent_selection();
    // Open while no catalog is cached yet: nothing is focused yet.
    let _ = picker.open_landing(Some(&claude_sel), None);
    assert!(picker.focused_model().is_none());

    // A pushed catalog arrives for the open Landing: focus & staged selection
    // populate immediately.
    let catalog = fresh_all_providers_catalog(
        Some(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Default,
        }),
        None,
        None,
    );
    picker.adopt_catalog(Origin::Local, catalog);
    assert_eq!(
        picker.focused_model().map(|m| &m.id),
        Some(&ModelId::new("claude-sonnet-4-6"))
    );
    assert_eq!(picker.staged_selection(), Some(&claude_sel));
}

#[test]
fn cycle_approval_posture_lives_in_model_for_landing_and_open_session() {
    let mut model = ClientModel::new(Workspace::directory(fixtures::root().to_path_buf()));
    // No provider selected yet on Landing.
    assert_eq!(
        model.plan_approval_posture_cycle(),
        PostureCycle::Unavailable(
            "No provider is selected to change its approval posture".to_owned()
        )
    );
    assert_eq!(model.cycle_approval_posture(), None);
    assert_eq!(
        model.composer_line(),
        Some("No provider is selected to change its approval posture")
    );

    // Choose Claude on Landing: EffectiveSettings::default() gives Auto -> cycles to Default.
    let claude_sel = claude_sonnet().default_agent_selection();
    let _ = fixtures::act(&mut model, ReaderAct::ChooseAgentSelection(claude_sel));
    let expected_first = ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::Default,
    };
    assert_eq!(
        model.plan_approval_posture_cycle(),
        PostureCycle::Landing(expected_first.clone())
    );
    assert_eq!(model.cycle_approval_posture(), None);
    assert_eq!(model.landing_approval_posture(), Some(expected_first));
    assert_eq!(model.composer_line(), None);

    // Cycling again advances to AcceptEdits.
    let expected_second = ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::AcceptEdits,
    };
    assert_eq!(model.cycle_approval_posture(), None);
    assert_eq!(model.landing_approval_posture(), Some(expected_second));

    // Provisional Session refuses posture cycling.
    fixtures::write(&mut model, "Wait for start");
    let _ = fixtures::submit(&mut model, shaman_protocol::PromptDelivery::Steer);
    assert_eq!(
        model.plan_approval_posture_cycle(),
        PostureCycle::Unavailable(
            "This session has not started yet, so its approval posture cannot be changed"
                .to_owned()
        )
    );

    // Open Session returns the Server update request.
    let mut snap = fixtures::snapshot();
    snap.session.approval_posture = Some(SessionApprovalPosture {
        value: ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Default,
        },
        pinned: false,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    });
    let mut open = fixtures::open_on(&snap);
    let request = open
        .cycle_approval_posture()
        .expect("open Session returns Server update request");
    assert_eq!(
        request.1,
        UpdateApprovalPostureRequest {
            posture: Some(ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::AcceptEdits,
            }),
        }
    );
}

fn acp_posture(permissions: shaman_protocol::AcpPermissions) -> ApprovalPosture {
    ApprovalPosture::Acp {
        provider_id: ProviderId::new("gemini"),
        permissions,
    }
}

fn acp_catalog(approval_posture: Option<ApprovalPosture>) -> ProviderModelCatalog {
    ProviderModelCatalog {
        provider: ProviderId::new("gemini"),
        display_name: "Gemini".to_owned(),
        models: vec![ModelDescriptor {
            provider: ProviderId::new("gemini"),
            id: ModelId::new("default"),
            display_name: "Default".to_owned(),
            description: String::new(),
            is_default: true,
            availability: ModelAvailability::Available,
            options: Vec::new(),
            details: ModelDetails::default(),
        }],
        status: ProviderCatalogStatus::Fresh,
        approval_posture,
        kind: Some(shaman_protocol::ProviderKind::Acp),
        capabilities: None,
    }
}

#[test]
fn an_acp_posture_reads_in_plain_words() {
    use shaman_protocol::AcpPermissions;
    assert_eq!(
        posture_plain_words(&acp_posture(AcpPermissions::Ask)),
        "Ask"
    );
    assert_eq!(
        posture_plain_words(&acp_posture(AcpPermissions::DontAsk)),
        "Don't ask"
    );
    assert_eq!(
        posture_plain_words(&acp_posture(AcpPermissions::AllowAll)),
        "Allow all"
    );
    assert_eq!(
        posture_plain_words(&acp_posture(AcpPermissions::Unknown)),
        UNKNOWN_POSTURE
    );
}

#[test]
fn whether_a_provider_has_a_posture_is_read_off_its_catalog() {
    use shaman_protocol::{AcpPermissions, ProviderKind};
    let has = |catalog| normalize_provider(catalog).has_approval_posture();
    let native = |provider: &str, kind, approval_posture| ProviderModelCatalog {
        provider: ProviderId::new(provider),
        display_name: provider.to_owned(),
        models: Vec::new(),
        status: ProviderCatalogStatus::Fresh,
        approval_posture,
        kind,
        capabilities: None,
    };
    // An ACP Provider has one whether or not its Server reports it.
    assert!(has(acp_catalog(None)));
    assert!(has(acp_catalog(Some(acp_posture(AcpPermissions::Ask)))));
    // A Native Provider has one where its Server reports it.
    let copilot = ApprovalPosture::Copilot {
        permissions: CopilotPermissions::Ask,
    };
    assert!(has(native(
        "copilot",
        Some(ProviderKind::Native),
        Some(copilot)
    )));
    assert!(!has(native("copilot", Some(ProviderKind::Native), None)));
}

#[test]
fn an_acp_providers_posture_is_one_group_of_its_three_values() {
    use shaman_protocol::AcpPermissions;
    let mut picker = ModelPicker::default();
    picker.adopt_catalog(
        Origin::Local,
        ModelCatalog {
            providers: vec![acp_catalog(Some(acp_posture(AcpPermissions::DontAsk)))],
        },
    );
    assert!(picker.provider_has_approval_posture(&Origin::Local, &ProviderId::new("gemini")));
    let current = acp_catalog(None).models[0].default_agent_selection();
    let settings = EffectiveSettings::default();
    let _req = picker.open(
        Some(&current),
        Some(ProviderId::new("gemini")),
        Some(SessionApprovalPosture {
            value: acp_posture(AcpPermissions::DontAsk),
            pinned: false,
            application: ApprovalPostureApplication::Applied,
            clamped: false,
        }),
        true,
    );
    let section = picker.posture_section(&settings).expect("posture section");
    assert_eq!(section.groups.len(), 1);
    let group = &section.groups[0];
    assert_eq!(group.label, ACP_PERMISSIONS_LABEL);
    assert_eq!(
        group
            .rows
            .iter()
            .map(|row| (row.native, row.words, row.from_setting))
            .collect::<Vec<_>>(),
        vec![
            ("ask", "Ask", false),
            ("dontAsk", "Don't ask", true),
            ("allowAll", "Allow all", false),
        ]
    );
    let follow = group.follow_setting.as_ref().expect("follow row");
    assert_eq!(follow.setting_words.as_deref(), Some("Don't ask"));
    assert!(follow.active);

    assert!(picker.choose_posture_override(acp_posture(AcpPermissions::AllowAll)));
    let applied = picker.apply().expect("the posture applies");
    assert_eq!(
        applied.posture,
        Some(UpdateApprovalPostureRequest {
            posture: Some(acp_posture(AcpPermissions::AllowAll)),
        })
    );
}

#[test]
fn cycling_an_open_sessions_acp_posture_asks_for_the_next_value() {
    use shaman_protocol::AcpPermissions;
    for (from, to) in [
        (AcpPermissions::Ask, AcpPermissions::DontAsk),
        (AcpPermissions::DontAsk, AcpPermissions::AllowAll),
        (AcpPermissions::AllowAll, AcpPermissions::Ask),
    ] {
        let mut snap = fixtures::snapshot();
        snap.session.approval_posture = Some(SessionApprovalPosture {
            value: acp_posture(from),
            pinned: false,
            application: ApprovalPostureApplication::Applied,
            clamped: false,
        });
        let mut open = fixtures::open_on(&snap);
        let (_, request) = open
            .cycle_approval_posture()
            .expect("open Session returns Server update request");
        assert_eq!(
            request,
            UpdateApprovalPostureRequest {
                posture: Some(acp_posture(to)),
            },
            "{from:?}"
        );
    }
}

/// An ACP Provider's Mode leads every option picker, the rest standing in
/// the order every Native Provider has listed them, whatever order the Model
/// declares them in.
#[test]
fn an_acp_providers_mode_leads_the_options_the_picker_lists() {
    let mode = ModelOptionDescriptor {
        id: ModelOptionId::new("mode"),
        label: "Mode".to_owned(),
        description: None,
        role: ModelOptionRole::Mode,
        kind: ModelOptionKind::Toggle { default: false },
    };
    let other = ModelOptionDescriptor {
        id: ModelOptionId::new("other"),
        label: "Other".to_owned(),
        description: None,
        role: ModelOptionRole::Other,
        kind: ModelOptionKind::Toggle { default: false },
    };
    let mut model = claude_sonnet();
    model.options = vec![
        other,
        reasoning_option("medium"),
        routing_tier_option(),
        mode,
    ];
    let ids = |options: Vec<&ModelOptionDescriptor>| {
        options
            .into_iter()
            .map(|option| option.id.to_string())
            .collect::<Vec<_>>()
    };
    let ordered = ["mode", "reasoning_effort", "routing_tier", "other"];
    assert_eq!(ids(super::in_picker_order(&model.options)), ordered);

    let mut picker = ModelPicker::default();
    picker.adopt_catalog(
        Origin::Local,
        ModelCatalog {
            providers: vec![ProviderModelCatalog {
                provider: ProviderId::new("claude"),
                display_name: "Claude".to_owned(),
                models: vec![model.clone()],
                status: ProviderCatalogStatus::Fresh,
                approval_posture: None,
                kind: None,
                capabilities: None,
            }],
        },
    );
    let current = model.default_agent_selection();
    let _ = picker.open(Some(&current), None, None, false);
    let rows = picker
        .option_rows()
        .into_iter()
        .map(|row| row.id.to_string())
        .collect::<Vec<_>>();
    assert_eq!(rows, ordered);
}

#[test]
fn setting_mode_browses_and_refreshes_local_without_mutating_remote_landing() {
    let remote = Origin::Remote("studio".to_owned());
    let mut picker = ModelPicker::default();

    let local_model = claude_sonnet();
    let mut remote_only = claude_opus();
    remote_only.id = ModelId::new("studio-only-model");
    remote_only.display_name = "Studio Only".to_owned();
    remote_only.is_default = true;

    picker.adopt_catalog(
        Origin::Local,
        ModelCatalog {
            providers: vec![ProviderModelCatalog {
                provider: ProviderId::new("claude"),
                display_name: "Claude".to_owned(),
                models: vec![local_model.clone()],
                status: ProviderCatalogStatus::Fresh,
                approval_posture: Some(ApprovalPosture::Claude {
                    permission_mode: ClaudePermissionMode::Default,
                }),
                kind: Some(ProviderKind::Native),
                capabilities: None,
            }],
        },
    );
    picker.look_at(remote.clone());
    picker.adopt_catalog(
        remote.clone(),
        ModelCatalog {
            providers: vec![ProviderModelCatalog {
                provider: ProviderId::new("claude"),
                display_name: "Claude".to_owned(),
                models: vec![remote_only.clone()],
                status: ProviderCatalogStatus::Fresh,
                approval_posture: None,
                kind: Some(ProviderKind::Native),
                capabilities: None,
            }],
        },
    );

    let req = picker.open_setting(None);
    assert_eq!(picker.purpose(), ModelPickerPurpose::Setting);
    assert_eq!(req.origin(), &Origin::Local);
    assert_eq!(picker.active_origin(), &Origin::Local);
    assert_eq!(
        picker.focused_model().map(|m| &m.id),
        Some(&local_model.id),
        "Setting mode must browse the Local catalog, not the Remote catalog"
    );

    // A Remote catalog push while open in Setting mode does not replace the open Local list.
    picker.adopt_catalog(
        remote.clone(),
        ModelCatalog {
            providers: vec![ProviderModelCatalog {
                provider: ProviderId::new("claude"),
                display_name: "Claude".to_owned(),
                models: vec![remote_only.clone()],
                status: ProviderCatalogStatus::Fresh,
                approval_posture: None,
                kind: Some(ProviderKind::Native),
                capabilities: None,
            }],
        },
    );
    assert_eq!(picker.focused_model().map(|m| &m.id), Some(&local_model.id));

    // Loading a Local refresh updates the Setting list and ignores the Session's Remote selection.
    let session_sel = remote_only.default_agent_selection();
    let local_extra = claude_opus();
    picker.load(
        &req,
        ModelCatalog {
            providers: vec![ProviderModelCatalog {
                provider: ProviderId::new("claude"),
                display_name: "Claude".to_owned(),
                models: vec![local_model.clone(), local_extra.clone()],
                status: ProviderCatalogStatus::Fresh,
                approval_posture: None,
                kind: Some(ProviderKind::Native),
                capabilities: None,
            }],
        },
        Some(&session_sel),
    );
    picker.finish(&req);
    assert!(
        picker.select_model(&local_extra.provider, &local_extra.id),
        "refreshed Local model is selectable"
    );

    // Retry also targets Origin::Local.
    let retry_req = picker.begin_retry();
    assert_eq!(retry_req.origin(), &Origin::Local);

    // Closing restores the picker's active_origin to the untouched Remote
    // Landing.
    picker.close();
    assert_eq!(picker.purpose(), ModelPickerPurpose::Landing);
    assert_eq!(picker.active_origin(), &remote);
    let landing_req = picker.open_landing(None, None);
    assert_eq!(landing_req.origin(), &remote);
    assert_eq!(picker.focused_model().map(|m| &m.id), Some(&remote_only.id));
}

#[test]
fn setting_mode_strips_user_only_options_keeps_only_non_default_overrides_and_hides_posture() {
    let mode_opt = ModelOptionDescriptor {
        id: ModelOptionId::new("mode"),
        label: "Mode".to_owned(),
        description: None,
        role: ModelOptionRole::Mode,
        kind: ModelOptionKind::Toggle { default: false },
    };
    let fast_opt = ModelOptionDescriptor {
        id: ModelOptionId::new("fast"),
        label: "Fast".to_owned(),
        description: None,
        role: ModelOptionRole::Speed,
        kind: ModelOptionKind::Toggle { default: false },
    };
    let mut model = claude_sonnet();
    model.options = vec![
        mode_opt,
        reasoning_option("medium"),
        routing_tier_option(),
        fast_opt,
    ];

    let mut picker = ModelPicker::default();
    picker.adopt_catalog(
        Origin::Local,
        ModelCatalog {
            providers: vec![ProviderModelCatalog {
                provider: ProviderId::new("claude"),
                display_name: "Claude".to_owned(),
                models: vec![model.clone()],
                status: ProviderCatalogStatus::Fresh,
                approval_posture: Some(ApprovalPosture::Claude {
                    permission_mode: ClaudePermissionMode::Default,
                }),
                kind: Some(ProviderKind::Native),
                capabilities: None,
            }],
        },
    );

    // Open with a selection carrying: a user-only RoutingTier, a user-only Mode,
    // an explicit default option (fast = false), and a real non-default override (reasoning = high).
    let dirty_current = AgentSelection {
        provider: model.provider.clone(),
        model: model.id.clone(),
        options: vec![
            ModelOptionSelection {
                id: ModelOptionId::new("routing_tier"),
                value: ModelOptionValue::Select {
                    choice: ModelOptionChoiceId::new("hydrafusion"),
                },
            },
            ModelOptionSelection {
                id: ModelOptionId::new("mode"),
                value: ModelOptionValue::Toggle { enabled: true },
            },
            ModelOptionSelection {
                id: ModelOptionId::new("fast"),
                value: ModelOptionValue::Toggle { enabled: false },
            },
            ModelOptionSelection {
                id: ModelOptionId::new("reasoning_effort"),
                value: ModelOptionValue::Select {
                    choice: ModelOptionChoiceId::new("high"),
                },
            },
        ],
    };

    let _req = picker.open_setting(Some(&dirty_current));

    // User-only options (mode, routing_tier) are stripped; only reasoning_effort and fast remain.
    let option_ids: Vec<_> = picker
        .option_rows()
        .into_iter()
        .map(|row| row.id.to_string())
        .collect();
    assert_eq!(option_ids, vec!["reasoning_effort", "fast"]);

    // Attempting to set stripped user-only options is refused.
    assert!(!picker.set_option_value(
        &ModelOptionId::new("routing_tier"),
        ModelOptionValue::Select {
            choice: ModelOptionChoiceId::new("hydrafusion"),
        },
    ));
    assert!(!picker.set_option_value(
        &ModelOptionId::new("mode"),
        ModelOptionValue::Toggle { enabled: true },
    ));

    // Approval Posture is completely hidden and cannot be staged or applied.
    let settings = EffectiveSettings::default();
    assert!(picker.posture_section(&settings).is_none());
    assert!(!picker.choose_posture_override(ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::AcceptEdits,
    }));
    assert!(!picker.choose_posture_follow_setting());
    assert!(!picker.step_posture(0, 1, &settings));

    // Initial staged selection contains ONLY the explicit non-default override (reasoning = high).
    assert_eq!(
        picker.staged_selection(),
        Some(&AgentSelection {
            provider: model.provider.clone(),
            model: model.id.clone(),
            options: vec![ModelOptionSelection {
                id: ModelOptionId::new("reasoning_effort"),
                value: ModelOptionValue::Select {
                    choice: ModelOptionChoiceId::new("high"),
                },
            }],
        })
    );

    // Changing reasoning_effort back to its default ("medium") drops it from staged options.
    assert!(picker.set_option_value(
        &ModelOptionId::new("reasoning_effort"),
        ModelOptionValue::Select {
            choice: ModelOptionChoiceId::new("medium"),
        },
    ));
    assert!(
        picker.staged_selection().unwrap().options.is_empty(),
        "default values must not be persisted as overrides"
    );

    // Toggling fast = true (non-default) persists only `fast`.
    assert!(picker.set_option_value(
        &ModelOptionId::new("fast"),
        ModelOptionValue::Toggle { enabled: true },
    ));
    assert!(picker.can_apply());
    let applied = picker.apply().expect("Setting-mode Use applies");
    assert_eq!(applied.posture, None);
    assert_eq!(applied.landing_posture, None);
    assert_eq!(
        applied.selection,
        Some(AgentSelection {
            provider: model.provider.clone(),
            model: model.id.clone(),
            options: vec![ModelOptionSelection {
                id: ModelOptionId::new("fast"),
                value: ModelOptionValue::Toggle { enabled: true },
            }],
        })
    );

    // Opening with `None` stages empty options and applies cleanly with empty options.
    let _req = picker.open_setting(None);
    assert!(picker.staged_selection().unwrap().options.is_empty());
    let applied = picker.apply().expect("default model applies");
    assert_eq!(
        applied.selection,
        Some(AgentSelection {
            provider: model.provider.clone(),
            model: model.id.clone(),
            options: Vec::new(),
        })
    );
}

#[test]
fn setting_mode_rows_mark_setting_pin_and_selection_readings_resolve_against_local() {
    let mut model = claude_sonnet();
    model.options = vec![reasoning_option("medium"), routing_tier_option()];
    let opus = claude_opus();

    let mut picker = ModelPicker::default();
    picker.adopt_catalog(
        Origin::Local,
        ModelCatalog {
            providers: vec![ProviderModelCatalog {
                provider: ProviderId::new("claude"),
                display_name: "Claude".to_owned(),
                models: vec![model.clone(), opus.clone()],
                status: ProviderCatalogStatus::Fresh,
                approval_posture: None,
                kind: Some(ProviderKind::Native),
                capabilities: None,
            }],
        },
    );
    // Turn Landing's Origin to a Remote whose catalog is empty.
    picker.look_at(Origin::Remote("studio".to_owned()));

    // Setting selection readings always read Origin::Local, ignore RoutingTier default,
    // and include only non-default non-user-only overrides.
    let pinned_no_overrides = AgentSelection {
        provider: model.provider.clone(),
        model: model.id.clone(),
        options: Vec::new(),
    };
    let texts: Vec<_> = picker
        .setting_selection_readings(&pinned_no_overrides)
        .expect("resolved in Local catalog")
        .into_iter()
        .map(|r| r.text)
        .collect();
    assert_eq!(texts, vec!["Claude", "Sonnet 4.6"]);

    let pinned_with_override = AgentSelection {
        provider: model.provider.clone(),
        model: model.id.clone(),
        options: vec![ModelOptionSelection {
            id: ModelOptionId::new("reasoning_effort"),
            value: ModelOptionValue::Select {
                choice: ModelOptionChoiceId::new("high"),
            },
        }],
    };
    let texts: Vec<_> = picker
        .setting_selection_readings(&pinned_with_override)
        .expect("resolved in Local catalog")
        .into_iter()
        .map(|r| r.text)
        .collect();
    assert_eq!(texts, vec!["Claude", "Sonnet 4.6", "High"]);

    // Unknown model returns None so callers fall back to `provider · model`.
    let missing = AgentSelection {
        provider: ProviderId::new("unknown"),
        model: ModelId::new("ghost-1"),
        options: Vec::new(),
    };
    assert!(picker.setting_selection_readings(&missing).is_none());

    // In Setting mode, `rows()` marks the Setting's pinned model as `current`,
    // ignoring the Session's current AgentSelection (`opus`).
    let _req = picker.open_setting(Some(&pinned_with_override));
    let session_sel = opus.default_agent_selection();
    let rows = picker.rows(Some(&session_sel));
    let current_models: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            ModelPickerRow::Model {
                model,
                current: true,
                ..
            } => Some(model.id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(current_models, vec![model.id.as_str()]);
}

#[test]
fn model_mentions_keep_provider_identity_and_highlight_as_machines_answer() {
    use crate::events::ManagedEvent;
    let mut client = fixtures::model();
    fixtures::own_lifecycle(
        &mut client,
        ManagedEvent::Remotes(vec![fixtures::paired("desk", "a")]),
    );
    let mut catalog = fresh_all_providers_catalog(None, None, None);
    let mut gpt = codex_model();
    gpt.provider = ProviderId::new("copilot");
    catalog.providers[2].models.push(gpt);
    fixtures::catalog(
        &mut client,
        &Origin::Remote("desk".into()),
        ManagedEvent::ModelCatalog(catalog.clone()),
    );
    let rows = client.model_mentions("copilot/gpt54", None);
    assert_eq!(rows.offered.len(), 1);
    assert_eq!(rows.offered[0].reference(), "model:copilot/gpt-5.4");
    let selected = &rows.offered[0].key;
    catalog.providers[2].models[1].availability = ModelAvailability::Unavailable;
    fixtures::own_lifecycle(&mut client, ManagedEvent::ModelCatalog(catalog));
    let rows = client.model_mentions("gpt54", Some(selected));
    assert_eq!(rows.offered.len(), 2);
    assert_eq!(rows.offered[0].reference(), "model:codex/gpt-5.4");
    assert_eq!(rows.offered[0].machines, ["local", "desk"]);
    assert_eq!(rows.offered[rows.selected].machines, ["desk"]);
    assert_eq!(rows.selected, 1);
    fixtures::own_lifecycle(&mut client, ManagedEvent::Remotes(vec![]));
    assert_eq!(client.model_mentions("gpt54", None).offered.len(), 1);
}

#[test]
fn model_mentions_offer_every_match_and_leave_a_highlight_far_down_in_its_place() {
    use crate::events::ManagedEvent;
    let mut client = fixtures::model();
    let mut catalog = fresh_all_providers_catalog(None, None, None);
    catalog.providers[0].models = (0..15)
        .map(|index| {
            let mut model = codex_model();
            model.id = ModelId::new(format!("many-{index:02}"));
            model.display_name = format!("Many {index:02}");
            model
        })
        .collect();
    fixtures::own_lifecycle(&mut client, ManagedEvent::ModelCatalog(catalog));

    let rows = client.model_mentions("many", None);
    assert_eq!(rows.offered.len(), 15);
    let held = client.model_mentions("many", Some(&rows.offered[12].key));
    assert_eq!(held.selected, 12);
    assert_eq!(held.offered, rows.offered, "the order holds");
}

#[test]
fn model_mention_labels_follow_catalog_names_without_options_or_a_machine() {
    use crate::events::ManagedEvent;
    let mut client = fixtures::model();
    let reference = "model:claude/claude-sonnet-4-6";
    let glyph = shaman_icons::provider_glyph("claude").unwrap();
    assert_eq!(
        client
            .model_mention_label("model:other/org/opus[1m]")
            .as_deref(),
        Some("other · org/opus[1m]")
    );
    fixtures::own_lifecycle(
        &mut client,
        ManagedEvent::Remotes(vec![fixtures::paired("desk", "a")]),
    );
    let mut catalog = fresh_all_providers_catalog(None, None, None);
    fixtures::catalog(
        &mut client,
        &Origin::Remote("desk".into()),
        ManagedEvent::ModelCatalog(catalog.clone()),
    );
    assert_eq!(
        client.model_mention_label(reference).unwrap(),
        format!("{glyph} Claude · Sonnet 4.6")
    );
    catalog.providers[0].models[0].display_name = "Sonnet".into();
    fixtures::own_lifecycle(&mut client, ManagedEvent::ModelCatalog(catalog));
    assert_eq!(
        client.model_mention_label(reference).unwrap(),
        format!("{glyph} Claude · Sonnet")
    );
}

#[test]
fn an_open_session_reads_its_own_servers_catalog_and_the_landing_its_own() {
    let studio = fixtures::studio();
    for (landing, elsewhere) in [
        (Origin::Local, studio.clone()),
        (studio.clone(), Origin::Local),
    ] {
        let mut model = fixtures::model();
        fixtures::act(&mut model, ReaderAct::MoveLanding(landing.clone()));
        let named = |name: &str| {
            let mut catalog = sample_catalog();
            for provider in &mut catalog.providers {
                for model in &mut provider.models {
                    if model.id == claude_sonnet().id {
                        model.display_name = name.to_owned();
                    }
                }
            }
            catalog
        };
        model
            .model_picker_mut()
            .adopt_catalog(landing.clone(), named("Landing's Sonnet"));
        model
            .model_picker_mut()
            .adopt_catalog(elsewhere.clone(), named("Session's Sonnet"));
        let sonnet = claude_sonnet().default_agent_selection();
        fixtures::act(&mut model, ReaderAct::ChooseAgentSelection(sonnet.clone()));
        let read = |model: &crate::client::ClientModel| {
            let provider = ProviderId::new("claude");
            let listed = model
                .model_picker()
                .catalog_for(model.model_picker().active_origin());
            listed
                .iter()
                .find(|listed| listed.provider == provider)
                .and_then(|listed| {
                    listed
                        .models
                        .iter()
                        .find(|model| model.id == claude_sonnet().id)
                })
                .map(|model| model.display_name.clone())
        };

        let mut session = fixtures::snapshot();
        session.session.agent_selection = Some(sonnet);
        fixtures::open_at(&mut model, elsewhere.clone(), &session);
        assert_eq!(model.model_picker().active_origin(), &elsewhere);
        assert_eq!(read(&model).as_deref(), Some("Session's Sonnet"));
        assert!(
            model
                .composer_agent_reading()
                .selection_parts
                .iter()
                .any(|part| part.contains("Session's Sonnet")),
            "{:?}",
            model.composer_agent_reading().selection_parts
        );

        fixtures::open_landing(&mut model);
        assert_eq!(read(&model).as_deref(), Some("Landing's Sonnet"));
        assert!(
            model
                .composer_agent_reading()
                .selection_parts
                .iter()
                .any(|part| part.contains("Landing's Sonnet"))
        );
    }
}
