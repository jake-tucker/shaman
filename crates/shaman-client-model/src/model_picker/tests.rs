use shaman_protocol::{
    AgentId, AgentIdentity, AgentSelection, ApprovalPosture, ApprovalPostureApplication,
    ClaudePermissionMode, CodexApprovalPolicy, CodexSandboxMode, CopilotPermissions,
    EffectiveSettings, ModelAdvisory, ModelAdvisorySeverity, ModelAvailability, ModelCatalog,
    ModelDescriptor, ModelDetails, ModelId, ModelOptionChoice, ModelOptionChoiceId,
    ModelOptionDescriptor, ModelOptionId, ModelOptionKind, ModelOptionRole, ModelOptionValue,
    ModelPrice, ModelPriceCategory, ModelPriceTier, ModelPrices, Outlook, ProviderCatalogStatus,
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
            },
        ],
    }
}

#[test]
fn plain_words_read_every_provider_posture_from_schema_descriptors() {
    assert_eq!(
        posture_plain_words(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Default
        }),
        "Ask each time"
    );
    assert_eq!(
        posture_plain_words(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::AcceptEdits
        }),
        "Accept edits"
    );
    assert_eq!(
        posture_plain_words(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::DontAsk
        }),
        "Never ask"
    );
    assert_eq!(
        posture_plain_words(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::BypassPermissions
        }),
        "Allow everything"
    );
    assert_eq!(
        posture_plain_words(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Auto
        }),
        "Auto"
    );
    assert_eq!(
        posture_plain_words(ApprovalPosture::Codex {
            approval_policy: CodexApprovalPolicy::OnRequest,
            sandbox_mode: CodexSandboxMode::WorkspaceWrite,
        }),
        "Ask when needed · Write in workspace"
    );
    assert_eq!(
        posture_plain_words(ApprovalPosture::Copilot {
            permissions: CopilotPermissions::AllowAll
        }),
        "Allow everything"
    );
    assert_eq!(
        posture_plain_words(ApprovalPosture::Unknown),
        UNKNOWN_POSTURE
    );
    assert_eq!(
        posture_plain_words(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Unknown
        }),
        UNKNOWN_POSTURE
    );
}

#[test]
fn picker_stages_edits_until_use_and_discards_on_close() {
    let mut picker = ModelPicker::default();
    picker.adopt_catalog(Outlook::Local, sample_catalog());
    let current = claude_sonnet().default_agent_selection();
    let settings = EffectiveSettings::default();
    let session_posture = SessionApprovalPosture {
        value: ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Default,
        },
        pinned: false,
        application: ApprovalPostureApplication::Applied,
    };

    let _req = picker.open(
        Some(&current),
        Some(ProviderId::new("claude")),
        Some(session_posture),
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
    picker.adopt_catalog(Outlook::Local, sample_catalog());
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
    picker.adopt_catalog(Outlook::Local, sample_catalog());
    let current = claude_sonnet().default_agent_selection();
    let settings = EffectiveSettings::default();
    let unknown_posture = SessionApprovalPosture {
        value: ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Unknown,
        },
        pinned: true,
        application: ApprovalPostureApplication::Applied,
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
    picker.adopt_catalog(Outlook::Local, sample_catalog());
    let auto = AgentSelection {
        provider: ProviderId::new("copilot"),
        model: ModelId::new("auto"),
        options: Vec::new(),
    };
    let readings: Vec<_> = picker
        .selection_readings(&auto, true)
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
        .selection_readings(&chosen, true)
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
        .adopt_catalog(Outlook::Local, sample_catalog());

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
    let reference = SessionReference::new(Outlook::Local, snapshot.session.id);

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
    picker.adopt_catalog(Outlook::Local, sample_catalog());
    let current = claude_sonnet().default_agent_selection();
    let session_posture = SessionApprovalPosture {
        value: ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Default,
        },
        pinned: false,
        application: ApprovalPostureApplication::Applied,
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
            .map(|r| r.value)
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
            .map(|r| r.value)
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
    codex_picker.adopt_catalog(Outlook::Local, codex_catalog);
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
    };
    let _ = codex_picker.open(
        Some(&codex_sel),
        Some(ProviderId::new("codex")),
        Some(codex_posture),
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
    picker.adopt_catalog(Outlook::Local, catalog);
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
    picker2.adopt_catalog(Outlook::Local, catalog2);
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
    let remote = Outlook::Remote("studio".to_owned());
    let mut catalog = sample_catalog();
    for p in &mut catalog.providers {
        if p.provider == ProviderId::new("claude") {
            p.approval_posture = Some(ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::DontAsk,
            });
        }
    }
    let mut picker = ModelPicker::default();
    picker.adopt_outlook(remote.clone());
    picker.adopt_catalog(remote, catalog);

    let current = claude_sonnet().default_agent_selection();
    let pinned_posture = SessionApprovalPosture {
        value: ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::AcceptEdits,
        },
        pinned: true,
        application: ApprovalPostureApplication::Applied,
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
            posture_plain_words(ApprovalPosture::Claude {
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
