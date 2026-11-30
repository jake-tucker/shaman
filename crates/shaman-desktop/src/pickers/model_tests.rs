//! Headless tests covering E7 (under-composer reading, unified Model/Options/Posture
//! picker, schema-derived posture words, open-Session Provider scoping, unavailable
//! Providers, working-Turn preservation, posture application statuses, unknown posture,
//! chords & slash commands, keyboard Tab order / arrows / Return / Esc, Routing Tier /
//! Reroute / Actual Model / loading & failed wording, narrow-window collapse, and scenes).

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::events::{ManagedEvent, RecoveryStatus, SessionEvent};
use shaman_client_model::model_picker::{
    FROM_NEXT_TURN, LOADING_MODELS, ModelListRequest, NO_MODELS_FOUND, POSTURE_APPLYING,
    POSTURE_NEXT_TURN, POSTURE_NOT_APPLIED, UNKNOWN_POSTURE, UNKNOWN_POSTURE_UPDATE_NOTICE,
};
use shaman_client_runtime::{Ask, Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    Activity, ActivityId, AgentId, AgentIdentity, AgentSelection, ApprovalPosture,
    ApprovalPostureApplication, ClaudePermissionMode, CodexApprovalPolicy, CodexSandboxMode,
    CopilotPermissions, MessageRole, MessageStatus, ModelAttribution, ModelCatalog, ModelId,
    ModelOptionChoiceId, ModelOptionId, ModelOptionSelection, ModelOptionValue, Outlook,
    ProviderCatalogStatus, ProviderId, ProviderModelCatalog, Reroute, RouteAction, RouteDecision,
    RouteStep, SessionApprovalPosture, SessionChange, SessionReference, SessionRevision,
    SessionSnapshot, SessionUpdate, TurnStatus, UpdateApprovalPostureRequest,
};

use crate::fixtures;
use crate::platform::Platform;
use crate::testing::{Opened, Opening, asked, element, find, hand, pose, press, running, text_of};
use crate::window::Window;

type DesktopReplies = Replies<crate::run::Desktop>;

const BARE: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: false,
    cmd: false,
    logo: false,
};

fn settled(rt: &mut Runtime<Window>) {
    for _ in 0..8 {
        rt.frame(0.25);
    }
}

fn focused(rt: &Runtime<Window>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

fn is_disabled(rt: &Runtime<Window>, key: &str) -> bool {
    rt.accessibility_tree()
        .nodes
        .iter()
        .find(|(_, node)| node.author_id() == Some(key))
        .is_some_and(|(_, node)| node.is_disabled())
}

fn is_checked(rt: &Runtime<Window>, key: &str) -> bool {
    rt.accessibility_tree()
        .nodes
        .iter()
        .find(|(_, node)| node.author_id() == Some(key))
        .and_then(|(_, node)| node.toggled())
        .is_some_and(|toggled| format!("{toggled:?}") == "True")
}

fn primary(platform: Platform) -> Mods {
    match platform {
        Platform::Mac => Mods { cmd: true, ..BARE },
        Platform::Windows | Platform::Linux => Mods { ctrl: true, ..BARE },
    }
}

fn send_key(rt: &mut Runtime<Window>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn send_text(rt: &mut Runtime<Window>, value: &str) {
    rt.key(KeyEvent {
        key: Key::Text(value.to_owned()),
        mods: BARE,
    });
    rt.frame(0.0);
}

fn send_chord(rt: &mut Runtime<Window>, platform: Platform, ch: char, shift: bool) {
    let mut mods = primary(platform);
    mods.shift = shift;
    send_key(rt, Key::Command(ch), mods);
}

fn attached_window(platform: Platform) -> (Runtime<Window>, DesktopReplies) {
    let Opened { mut rt, .. } = Opening::new().open();
    let replies = running(&mut rt);
    rt.update(move |w, _| {
        w.platform = platform;
        w.sidebar.clock = crate::sessions::Clock::Held(Rc::new(Cell::new(crate::testing::NOW)));
    });
    rt.frame(0.0);
    settled(&mut rt);
    (rt, replies)
}

fn deliver_catalog(rt: &mut Runtime<Window>, catalog: ModelCatalog) {
    hand(
        rt,
        RuntimeEvent::Catalog {
            origin: Outlook::Local,
            event: ManagedEvent::ModelCatalog(catalog),
        },
    );
    settled(rt);
}

fn fresh_catalog_all_providers() -> ModelCatalog {
    let mut catalog = fixtures::sample_model_catalog();
    for provider in &mut catalog.providers {
        provider.status = ProviderCatalogStatus::Fresh;
    }
    catalog
}

fn take_list_models_request(replies: &mut DesktopReplies) -> Option<ModelListRequest> {
    asked(replies).into_iter().find_map(|ask| match ask {
        Ask::Runtime(RuntimeRequest::ListModels(req)) => Some(req),
        _ => None,
    })
}

fn open_session_with(
    rt: &mut Runtime<Window>,
    mut snap: SessionSnapshot,
    selection: AgentSelection,
    posture: Option<SessionApprovalPosture>,
) -> SessionReference {
    snap.session.agent_selection = Some(selection);
    snap.session.approval_posture = posture;
    let reference = SessionReference::new(Outlook::Local, snap.session.id);
    let r = reference.clone();
    rt.update(move |w, _| w.open_session(r));
    rt.frame(0.0);
    hand(
        rt,
        RuntimeEvent::SessionAttached {
            reference: reference.clone(),
            snapshot: Box::new(snap),
        },
    );
    settled(rt);
    reference
}

fn claude_selection(model: &str, effort: &str) -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new("claude"),
        model: ModelId::new(model),
        options: vec![ModelOptionSelection {
            id: ModelOptionId::new("reasoning_effort"),
            value: ModelOptionValue::Select {
                choice: ModelOptionChoiceId::new(effort),
            },
        }],
    }
}

fn codex_selection(model: &str, effort: &str) -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new("codex"),
        model: ModelId::new(model),
        options: vec![ModelOptionSelection {
            id: ModelOptionId::new("reasoning_effort"),
            value: ModelOptionValue::Select {
                choice: ModelOptionChoiceId::new(effort),
            },
        }],
    }
}

fn all_text(rt: &Runtime<Window>) -> String {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn scroll_detail_to(rt: &mut Runtime<Window>, target: &str) {
    let pane = element(rt, "model-picker-detail-pane").rect;
    let x = pane[0] + pane[2] * 0.5;
    let y = pane[1] + pane[3] * 0.5;
    for _ in 0..32 {
        let item = element(rt, target).rect;
        let item_cy = item[1] + item[3] * 0.5;
        if item_cy >= pane[1] + 4.0 && item_cy <= pane[1] + pane[3] - 4.0 {
            return;
        }
        rt.wheel(x, y, -120.0);
        rt.frame(1.0 / 60.0);
    }
    settled(rt);
}

// ---------------------------------------------------------------------------
// Criteria 1 & 2: List pane (search, headings, current/default, !, price) and
// details pane (id, description, warning box, advisory, prices, context, output,
// images).
// ---------------------------------------------------------------------------

#[test]
fn landing_picker_lists_providers_badges_warning_price_search_and_details() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let mut catalog = fresh_catalog_all_providers();
    // Make Copilot Auto not accept images so we verify both "Accepted" and "Not accepted".
    for provider in &mut catalog.providers {
        if provider.provider == ProviderId::new("copilot") {
            for model in &mut provider.models {
                model.details.accepts_images = Some(false);
            }
        }
    }
    deliver_catalog(&mut rt, catalog.clone());
    let _ = asked(&mut replies);

    // Under-composer reading is visible on Landing and pressing it opens the picker.
    assert!(find(&rt, "composer-agent-reading").is_some());
    press(&mut rt, "composer-agent-reading");
    settled(&mut rt);

    assert!(rt.state.model.model_picker().is_open());
    let req =
        take_list_models_request(&mut replies).expect("opening picker requests fresh model list");
    hand(
        &mut rt,
        RuntimeEvent::ModelsRefreshed {
            request: req,
            catalog,
        },
    );
    settled(&mut rt);

    // Criterion 1: Provider headings, current/default badges, ! warning, relative price.
    assert!(find(&rt, "model-picker-provider-claude").is_some());
    assert!(find(&rt, "model-picker-provider-codex").is_some());
    assert!(find(&rt, "model-picker-provider-copilot").is_some());

    let sonnet_key = "model-picker-model-claude-claude-sonnet-4-6";
    let opus_key = "model-picker-model-claude-claude-opus-4-6";
    let auto_key = "model-picker-model-copilot-auto";
    assert!(find(&rt, sonnet_key).is_some());
    assert!(find(&rt, opus_key).is_some());
    assert_eq!(text_of(&rt, &format!("{sonnet_key}-warning")), "!");
    assert_eq!(text_of(&rt, &format!("{opus_key}-price")), "$$$$");
    assert_eq!(text_of(&rt, &format!("{sonnet_key}-price")), "$$");
    assert_eq!(text_of(&rt, &format!("{auto_key}-price")), "$");

    let list_text = all_text(&rt);
    assert!(list_text.contains("default"), "default badge shown");

    // Search filters Models and shows TUI empty wording when nothing matches.
    send_text(&mut rt, "opus");
    settled(&mut rt);
    assert!(find(&rt, opus_key).is_some());
    assert!(find(&rt, sonnet_key).is_none());

    send_text(&mut rt, "zzz");
    settled(&mut rt);
    assert_eq!(text_of(&rt, "model-picker-empty"), NO_MODELS_FOUND);

    // Clear search and select Sonnet to verify Criterion 2 details pane.
    for _ in 0..7 {
        send_key(&mut rt, Key::Backspace, BARE);
    }
    settled(&mut rt);
    press(&mut rt, sonnet_key);
    settled(&mut rt);

    assert_eq!(text_of(&rt, "model-picker-detail-id"), "claude-sonnet-4-6");
    assert!(text_of(&rt, "model-picker-detail-description").contains("Fast everyday coding model"));
    // Warning in its own box, plus separate info advisory.
    assert!(find(&rt, "model-picker-warning-0").is_some());
    assert!(find(&rt, "model-picker-advisory-0").is_some());
    let detail_text = all_text(&rt);
    assert!(
        detail_text.contains("Prompts may be retained per policy"),
        "warning box renders warning text"
    );
    assert!(
        detail_text.contains("https://example.test/policy"),
        "warning links render in plain text"
    );
    assert!(detail_text.contains("Balances speed with step-by-step reasoning."));
    assert!(detail_text.contains("USD per 1M tokens"));
    assert!(detail_text.contains("Input"));
    assert!(detail_text.contains("Output"));
    assert!(detail_text.contains("3.75"));
    assert!(detail_text.contains("Context window"));
    assert!(detail_text.contains("200K"));
    assert!(detail_text.contains("Output limit"));
    assert!(detail_text.contains("64K"));
    assert!(detail_text.contains("Images"));
    assert!(detail_text.contains("Accepted"));

    // Selecting Copilot Auto shows "Not accepted" for images.
    press(&mut rt, auto_key);
    settled(&mut rt);
    assert!(all_text(&rt).contains("Not accepted"));

    // Nothing applied to Landing until "Use": Esc cancels.
    let before = rt.state.model.agent_selection().cloned();
    send_key(&mut rt, Key::Escape, BARE);
    settled(&mut rt);
    assert!(!rt.state.model.model_picker().is_open());
    assert_eq!(rt.state.model.agent_selection().cloned(), before);
}

// ---------------------------------------------------------------------------
// Criterion 3: Posture rows from schema descriptors, follow-Setting last row,
// override fill vs Setting tick, nothing applies until "Use".
// ---------------------------------------------------------------------------

#[test]
fn posture_rows_read_from_schema_descriptors_with_override_fill_setting_tick_and_follow_row() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let catalog = fresh_catalog_all_providers();
    deliver_catalog(&mut rt, catalog.clone());

    let s1 = fixtures::session();
    open_session_with(
        &mut rt,
        fixtures::snapshot(&s1, "Claude work"),
        claude_selection("claude-sonnet-4-6", "medium"),
        Some(SessionApprovalPosture {
            value: ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::Default,
            },
            pinned: false,
            application: ApprovalPostureApplication::Applied,
        }),
    );
    let _ = asked(&mut replies);

    // Under-composer reading shows Provider · Model · Options (omitting default Speed = Off) · Posture.
    assert_eq!(
        text_of(&rt, "composer-agent-selection"),
        "Claude · Sonnet 4.6 · Medium"
    );
    assert_eq!(text_of(&rt, "composer-agent-posture"), "Ask each time");

    press(&mut rt, "composer-agent-reading");
    settled(&mut rt);
    if let Some(req) = take_list_models_request(&mut replies) {
        hand(
            &mut rt,
            RuntimeEvent::ModelsRefreshed {
                request: req,
                catalog: catalog.clone(),
            },
        );
        settled(&mut rt);
    }

    // Current badge appears on current Model in open Session.
    let picker_text = all_text(&rt);
    assert!(picker_text.contains("current"));
    // Posture rows show plain words, meaning, native value, and follow-Setting row.
    assert!(picker_text.contains("Ask each time"));
    assert!(picker_text.contains("default"));
    assert!(picker_text.contains("Accept edits"));
    assert!(picker_text.contains("acceptEdits"));
    assert!(picker_text.contains("Follow Claude setting"));

    // Setting row is checked (tick), non-setting rows are unchecked.
    assert!(
        is_checked(&rt, "model-picker-posture-row-0-0"),
        "Setting value starts ticked"
    );
    assert!(find(&rt, "model-picker-posture-row-0-0-tick").is_some());
    assert!(!is_checked(&rt, "model-picker-posture-row-0-1"));
    assert!(is_checked(&rt, "model-picker-posture-follow"));

    // Scroll detail pane down so posture rows are inside the hit-test viewport, then press one.
    scroll_detail_to(&mut rt, "model-picker-posture-row-0-1");
    press(&mut rt, "model-picker-posture-row-0-1");
    settled(&mut rt);
    assert!(
        asked(&mut replies).is_empty(),
        "staging a posture must not send UpdateApprovalPosture before Use"
    );
    assert!(
        is_checked(&rt, "model-picker-posture-row-0-1"),
        "staged override is marked active"
    );
    assert!(!is_checked(&rt, "model-picker-posture-follow"));

    // Pressing "Use" sends UpdateApprovalPosture with the override.
    press(&mut rt, "model-picker-use");
    settled(&mut rt);
    let sent = asked(&mut replies);
    assert!(
        sent.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::UpdateApprovalPosture {
                request: UpdateApprovalPostureRequest {
                    posture: Some(ApprovalPosture::Claude {
                        permission_mode: ClaudePermissionMode::AcceptEdits,
                    }),
                },
                ..
            })
        )),
        "Use sends UpdateApprovalPosture override: {sent:?}"
    );

    // Re-open with pinned posture and choose "Follow Claude's setting" -> sends posture: None.
    let s2 = fixtures::session();
    open_session_with(
        &mut rt,
        fixtures::snapshot(&s2, "Pinned"),
        claude_selection("claude-sonnet-4-6", "medium"),
        Some(SessionApprovalPosture {
            value: ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::AcceptEdits,
            },
            pinned: true,
            application: ApprovalPostureApplication::Applied,
        }),
    );
    let _ = asked(&mut replies);
    press(&mut rt, "composer-agent-reading");
    settled(&mut rt);
    if let Some(req) = take_list_models_request(&mut replies) {
        hand(
            &mut rt,
            RuntimeEvent::ModelsRefreshed {
                request: req,
                catalog: catalog.clone(),
            },
        );
        settled(&mut rt);
    }
    scroll_detail_to(&mut rt, "model-picker-posture-follow");
    press(&mut rt, "model-picker-posture-follow");
    settled(&mut rt);
    press(&mut rt, "model-picker-use");
    settled(&mut rt);
    let sent = asked(&mut replies);
    assert!(
        sent.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::UpdateApprovalPosture {
                request: UpdateApprovalPostureRequest { posture: None },
                ..
            })
        )),
        "Follow setting row sends posture: None: {sent:?}"
    );

    // Codex Session shows BOTH posture dimensions (Approval policy + Sandbox) from schema.
    let s3 = fixtures::session();
    open_session_with(
        &mut rt,
        fixtures::snapshot(&s3, "Codex work"),
        codex_selection("gpt-5.4", "medium"),
        Some(SessionApprovalPosture {
            value: ApprovalPosture::Codex {
                approval_policy: CodexApprovalPolicy::OnRequest,
                sandbox_mode: CodexSandboxMode::WorkspaceWrite,
            },
            pinned: false,
            application: ApprovalPostureApplication::Applied,
        }),
    );
    assert_eq!(
        text_of(&rt, "composer-agent-posture"),
        "Ask when needed · Write in workspace"
    );
    press(&mut rt, "composer-agent-reading");
    settled(&mut rt);
    if let Some(req) = take_list_models_request(&mut replies) {
        hand(
            &mut rt,
            RuntimeEvent::ModelsRefreshed {
                request: req,
                catalog,
            },
        );
        settled(&mut rt);
    }
    assert!(find(&rt, "model-picker-posture-0").is_some());
    assert!(find(&rt, "model-picker-posture-1").is_some());
    let codex_text = all_text(&rt);
    assert!(codex_text.contains("Approval policy"));
    assert!(codex_text.contains("on-request"));
    assert!(codex_text.contains("Sandbox"));
    assert!(codex_text.contains("workspace-write"));
    assert!(codex_text.contains("Follow Codex setting"));
}

// ---------------------------------------------------------------------------
// Criterion 4: Open Session scopes to its Provider with reason; unavailable
// Provider keeps its place with reason, retry row, and inert Models.
// ---------------------------------------------------------------------------

#[test]
fn open_session_scopes_to_provider_and_unavailable_provider_keeps_place_with_retry_and_inert_models()
 {
    let (mut rt, mut replies) = attached_window(Platform::Mac);

    // `sample_model_catalog()` has Codex Unavailable (NotSignedIn) with cached gpt-5.4.
    let catalog = fixtures::sample_model_catalog();
    deliver_catalog(&mut rt, catalog.clone());
    let _ = asked(&mut replies);

    // On Landing: unavailable Codex keeps its place, its retry row shows reason/message/fix,
    // and its cached Models are greyed / disabled and take no press.
    press(&mut rt, "composer-agent-reading");
    settled(&mut rt);
    if let Some(req) = take_list_models_request(&mut replies) {
        hand(
            &mut rt,
            RuntimeEvent::ModelsRefreshed {
                request: req,
                catalog: catalog.clone(),
            },
        );
        settled(&mut rt);
    }

    assert!(find(&rt, "model-picker-provider-claude").is_some());
    assert!(find(&rt, "model-picker-provider-codex").is_some());
    assert!(find(&rt, "model-picker-retry-codex").is_some());
    let text = all_text(&rt);
    assert!(text.contains("Retry Codex:"));
    assert!(text.contains("Not signed in to Codex"));
    assert!(text.contains("Run `codex login` in a terminal."));

    let codex_model_key = "model-picker-model-codex-gpt-5.4";
    assert!(find(&rt, codex_model_key).is_some());
    assert!(
        is_disabled(&rt, codex_model_key),
        "Model under unavailable Provider must be disabled"
    );
    let focused_before = rt
        .state
        .model
        .model_picker()
        .focused_model()
        .map(|m| m.id.clone());
    press(&mut rt, codex_model_key);
    settled(&mut rt);
    assert_eq!(
        rt.state
            .model
            .model_picker()
            .focused_model()
            .map(|m| m.id.clone()),
        focused_before,
        "pressing an unavailable Provider's Model does nothing"
    );

    // Pressing the retry row asks the runtime to list models again.
    let _ = asked(&mut replies);
    press(&mut rt, "model-picker-retry-codex");
    settled(&mut rt);
    assert!(
        take_list_models_request(&mut replies).is_some(),
        "pressing Retry asks the Provider again"
    );

    send_key(&mut rt, Key::Escape, BARE);
    settled(&mut rt);

    // In an open Claude Session: lists Claude alone and says why.
    let s1 = fixtures::session();
    open_session_with(
        &mut rt,
        fixtures::snapshot(&s1, "Scoped"),
        claude_selection("claude-sonnet-4-6", "medium"),
        None,
    );
    press(&mut rt, "composer-agent-reading");
    settled(&mut rt);
    assert!(find(&rt, "model-picker-provider-claude").is_some());
    assert!(find(&rt, "model-picker-provider-codex").is_none());
    assert!(find(&rt, "model-picker-provider-copilot").is_none());
    assert!(
        text_of(&rt, "model-picker-scope-note").contains(
            "This session is bound to Claude. Start a new session to use another provider."
        )
    );
}

// ---------------------------------------------------------------------------
// Criterion 5: Change during a working Turn reads "from the next turn", and
// Working Indicator keeps naming the Model the Turn began with.
// ---------------------------------------------------------------------------

#[test]
fn change_during_working_turn_reads_from_next_turn_and_working_indicator_keeps_original_model() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let catalog = fresh_catalog_all_providers();
    deliver_catalog(&mut rt, catalog.clone());

    let s1 = fixtures::session();
    let mut snap = fixtures::snapshot(&s1, "Working");
    snap.session.status = shaman_protocol::SessionStatus::Active;
    snap.session.working_since = Some(shaman_protocol::SessionTimestamp(
        crate::testing::NOW - 5_000,
    ));
    let mut active_turn = fixtures::turn(TurnStatus::Active);
    active_turn.agent = Some(AgentIdentity {
        agent: AgentId::new("agent"),
        selection: claude_selection("claude-sonnet-4-6", "medium"),
    });
    let turn_id = active_turn.id;
    snap.turns.push(active_turn);
    fixtures::say(
        &mut snap,
        turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Refactor the parser",
    );
    open_session_with(
        &mut rt,
        snap,
        claude_selection("claude-sonnet-4-6", "medium"),
        None,
    );
    let _ = asked(&mut replies);

    assert!(find(&rt, "composer-agent-next-turn").is_none());
    let working_before = element(&rt, crate::transcript::WORKING_INDICATOR)
        .label
        .unwrap_or_default();
    assert!(
        working_before.contains("Sonnet 4.6"),
        "Working Indicator names the Model the Turn began with, got {working_before:?}"
    );

    // Open picker while Turn works, switch to Opus 4.6, and press Use.
    press(&mut rt, "composer-agent-reading");
    settled(&mut rt);
    if let Some(req) = take_list_models_request(&mut replies) {
        hand(
            &mut rt,
            RuntimeEvent::ModelsRefreshed {
                request: req,
                catalog,
            },
        );
        settled(&mut rt);
    }
    press(&mut rt, "model-picker-model-claude-claude-opus-4-6");
    settled(&mut rt);
    press(&mut rt, "model-picker-use");
    settled(&mut rt);

    // Under-composer reading shows Opus 4.6 AND "from the next turn".
    assert!(text_of(&rt, "composer-agent-selection").contains("Opus 4.6"));
    assert_eq!(text_of(&rt, "composer-agent-next-turn"), FROM_NEXT_TURN);

    // Working Indicator still names "Sonnet 4.6" (NOT "Opus 4.6")!
    let working_after = element(&rt, crate::transcript::WORKING_INDICATOR)
        .label
        .unwrap_or_default();
    assert!(
        working_after.contains("Sonnet 4.6"),
        "working indicator keeps naming the Turn's starting model, got {working_after:?}"
    );
    assert!(
        !working_after.contains("Opus 4.6"),
        "working indicator must not switch to the next turn's model, got {working_after:?}"
    );
}

// ---------------------------------------------------------------------------
// Criterion 6: Posture application statuses: "applying…",
// "posture from the next turn", and "posture not applied" + "Try again".
// ---------------------------------------------------------------------------

#[test]
fn posture_application_statuses_applying_next_turn_and_failed_with_try_again() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    deliver_catalog(&mut rt, fresh_catalog_all_providers());

    let s1 = fixtures::session();
    let reference = open_session_with(
        &mut rt,
        fixtures::snapshot(&s1, "Posture states"),
        claude_selection("claude-sonnet-4-6", "medium"),
        Some(SessionApprovalPosture {
            value: ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::Default,
            },
            pinned: false,
            application: ApprovalPostureApplication::Applied,
        }),
    );
    let _ = asked(&mut replies);

    // Trigger posture change via ⌘G -> immediately reads "applying…".
    send_chord(&mut rt, Platform::Mac, 'g', false);
    settled(&mut rt);
    assert_eq!(text_of(&rt, "composer-posture-status"), POSTURE_APPLYING);
    let sent = asked(&mut replies);
    assert!(sent.iter().any(|ask| matches!(
        ask,
        Ask::Runtime(RuntimeRequest::UpdateApprovalPosture { .. })
    )));

    // Server refuses -> reads "posture not applied" with sibling "Try again" button.
    hand(
        &mut rt,
        RuntimeEvent::ApprovalPostureUpdateFailed {
            session: reference.clone(),
            error: "permission denied".to_owned(),
        },
    );
    settled(&mut rt);
    assert_eq!(text_of(&rt, "composer-posture-status"), POSTURE_NOT_APPLIED);
    assert!(find(&rt, "composer-posture-retry").is_some());

    // Pressing "Try again" resends UpdateApprovalPosture and reads "applying…".
    press(&mut rt, "composer-posture-retry");
    settled(&mut rt);
    assert_eq!(text_of(&rt, "composer-posture-status"), POSTURE_APPLYING);
    assert!(find(&rt, "composer-posture-retry").is_none());
    let retried = asked(&mut replies);
    assert!(retried.iter().any(|ask| matches!(
        ask,
        Ask::Runtime(RuntimeRequest::UpdateApprovalPosture { .. })
    )));

    // Server confirms NextTurn application -> reads "posture from the next turn".
    let next_posture = SessionApprovalPosture {
        value: ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::AcceptEdits,
        },
        pinned: true,
        application: ApprovalPostureApplication::NextTurn,
    };
    hand(
        &mut rt,
        RuntimeEvent::ApprovalPostureUpdated {
            session: reference.clone(),
        },
    );
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id: s1.id,
            revision: SessionRevision(2),
            changes: vec![SessionChange::ApprovalPostureChanged {
                approval_posture: Some(next_posture),
            }],
        })),
    );
    settled(&mut rt);
    assert_eq!(text_of(&rt, "composer-agent-posture"), "Accept edits");
    assert_eq!(text_of(&rt, "composer-posture-status"), POSTURE_NEXT_TURN);
}

// ---------------------------------------------------------------------------
// Criterion 7: Unknown posture reads "Unknown posture", picker lists known
// values unticked over the update notice.
// ---------------------------------------------------------------------------

#[test]
fn unknown_posture_reads_unknown_and_lists_known_values_unticked_over_update_notice() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let catalog = fresh_catalog_all_providers();
    deliver_catalog(&mut rt, catalog.clone());

    for unknown in [
        ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Unknown,
        },
        ApprovalPosture::Unknown,
    ] {
        let s = fixtures::session();
        open_session_with(
            &mut rt,
            fixtures::snapshot(&s, "Unknown posture"),
            claude_selection("claude-sonnet-4-6", "medium"),
            Some(SessionApprovalPosture {
                value: unknown,
                pinned: true,
                application: ApprovalPostureApplication::Applied,
            }),
        );
        let _ = asked(&mut replies);

        assert_eq!(text_of(&rt, "composer-agent-posture"), UNKNOWN_POSTURE);

        press(&mut rt, "composer-agent-reading");
        settled(&mut rt);
        if let Some(req) = take_list_models_request(&mut replies) {
            hand(
                &mut rt,
                RuntimeEvent::ModelsRefreshed {
                    request: req,
                    catalog: catalog.clone(),
                },
            );
            settled(&mut rt);
        }

        assert_eq!(
            text_of(&rt, "model-picker-posture-unknown-notice"),
            UNKNOWN_POSTURE_UPDATE_NOTICE
        );
        // Every known value (all 5 Claude modes) is listed and NONE are ticked/checked.
        for i in 0..5 {
            assert!(
                !is_checked(&rt, &format!("model-picker-posture-row-0-{i}")),
                "known posture row {i} must not be ticked for unknown posture {unknown:?}"
            );
            assert!(
                find(&rt, &format!("model-picker-posture-row-0-{i}-tick")).is_none(),
                "known posture row {i} must not show tick for unknown posture {unknown:?}"
            );
        }
        assert!(!is_checked(&rt, "model-picker-posture-follow"));

        // Selecting a known value and pressing Use overrides the unknown posture.
        scroll_detail_to(&mut rt, "model-picker-posture-row-0-1");
        press(&mut rt, "model-picker-posture-row-0-1");
        settled(&mut rt);
        press(&mut rt, "model-picker-use");
        settled(&mut rt);
        let sent = asked(&mut replies);
        assert!(sent.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::UpdateApprovalPosture {
                request: UpdateApprovalPostureRequest {
                    posture: Some(ApprovalPosture::Claude {
                        permission_mode: ClaudePermissionMode::AcceptEdits,
                    }),
                },
                ..
            })
        )));
    }
}

// ---------------------------------------------------------------------------
// Criterion 8: Chords (⇧⌘M / Ctrl+Shift+M, ⌘T / Ctrl+T, ⌘G / Ctrl+G),
// slash commands (/models, /options, /posture), overlay dimming & unreachable
// Remote refusal.
// ---------------------------------------------------------------------------

#[test]
fn chords_slash_commands_reasoning_and_posture_cycles_and_unreachable_remote() {
    for platform in Platform::ALL {
        let (mut rt, mut replies) = attached_window(platform);
        let catalog = fresh_catalog_all_providers();
        deliver_catalog(&mut rt, catalog.clone());

        let s1 = fixtures::session();
        open_session_with(
            &mut rt,
            fixtures::snapshot(&s1, "Chords"),
            claude_selection("claude-sonnet-4-6", "medium"),
            Some(SessionApprovalPosture {
                value: ApprovalPosture::Claude {
                    permission_mode: ClaudePermissionMode::Default,
                },
                pinned: false,
                application: ApprovalPostureApplication::Applied,
            }),
        );
        let _ = asked(&mut replies);

        // ⇧⌘M / Ctrl+Shift+M opens picker, marks window covered (dims menu bar), blocks palette.
        send_chord(&mut rt, platform, 'm', true);
        settled(&mut rt);
        assert!(
            rt.state.model.model_picker().is_open(),
            "{platform:?}: primary+shift+M opens Model Picker"
        );
        assert!(rt.state.overlay_open());
        send_chord(&mut rt, platform, 'p', true);
        settled(&mut rt);
        assert!(
            !rt.state.model.command_palette().is_open(),
            "{platform:?}: palette chord blocked while Model Picker is open"
        );
        send_key(&mut rt, Key::Escape, BARE);
        settled(&mut rt);
        assert!(!rt.state.model.model_picker().is_open());

        // /models, /options, /posture open the picker and clear the composer draft.
        for slash in ["/models", "/options", "/posture"] {
            send_text(&mut rt, slash);
            send_key(&mut rt, Key::Enter, BARE);
            settled(&mut rt);
            assert!(
                rt.state.model.model_picker().is_open(),
                "{platform:?}: {slash} opens Model Picker"
            );
            assert!(
                rt.state.composer.text.is_empty(),
                "{platform:?}: {slash} clears draft without sending prompt"
            );
            send_key(&mut rt, Key::Escape, BARE);
            settled(&mut rt);
        }

        // ⌘T / Ctrl+T cycles reasoning effort (medium -> high).
        send_chord(&mut rt, platform, 't', false);
        settled(&mut rt);
        assert!(
            text_of(&rt, "composer-agent-selection").contains("High"),
            "{platform:?}: primary+T advances reasoning effort"
        );

        // ⌘G / Ctrl+G cycles approval posture and dispatches UpdateApprovalPosture.
        let _ = asked(&mut replies);
        send_chord(&mut rt, platform, 'g', false);
        settled(&mut rt);
        assert!(
            asked(&mut replies).iter().any(|ask| matches!(
                ask,
                Ask::Runtime(RuntimeRequest::UpdateApprovalPosture { .. })
            )),
            "{platform:?}: primary+G cycles posture"
        );
    }

    // Unreachable Remote disables under-composer reading and refuses ⇧⌘M.
    let (mut rt, _replies) = attached_window(Platform::Mac);
    let remote = Outlook::Remote("devbox".to_owned());
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: remote.clone(),
            event: ManagedEvent::Recovering(RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_millis(50),
                unreachable: None,
            }),
        },
    );
    hand(&mut rt, RuntimeEvent::GraceElapsed(remote.clone()));
    rt.update(move |w, _| w.turn_outlook(remote));
    settled(&mut rt);
    assert!(
        is_disabled(&rt, "composer-agent-reading"),
        "reading disabled when target Remote is unreachable"
    );
    send_chord(&mut rt, Platform::Mac, 'm', true);
    settled(&mut rt);
    assert!(!rt.state.model.model_picker().is_open());
    assert!(
        find(&rt, "composer-line").is_some(),
        "refusing chord on unreachable Remote writes notice"
    );
}

// ---------------------------------------------------------------------------
// Criteria 9 & 11: Search holds keys, list keys move Models, Tab order walks
// options and posture rows where arrows step values, Return is Use, Esc shuts
// with nothing applied and restores focus to composer.
// ---------------------------------------------------------------------------

#[test]
fn keyboard_navigation_tab_order_arrows_return_is_use_and_esc_discards() {
    for platform in Platform::ALL {
        let (mut rt, mut replies) = attached_window(platform);
        let catalog = fresh_catalog_all_providers();
        deliver_catalog(&mut rt, catalog.clone());

        let s1 = fixtures::session();
        open_session_with(
            &mut rt,
            fixtures::snapshot(&s1, "Tab order Claude"),
            claude_selection("claude-sonnet-4-6", "medium"),
            Some(SessionApprovalPosture {
                value: ApprovalPosture::Claude {
                    permission_mode: ClaudePermissionMode::Default,
                },
                pinned: false,
                application: ApprovalPostureApplication::Applied,
            }),
        );
        let _ = asked(&mut replies);

        send_chord(&mut rt, platform, 'm', true);
        settled(&mut rt);
        if let Some(req) = take_list_models_request(&mut replies) {
            hand(
                &mut rt,
                RuntimeEvent::ModelsRefreshed {
                    request: req,
                    catalog: catalog.clone(),
                },
            );
            settled(&mut rt);
        }

        // Search field holds focus initially.
        assert_eq!(focused(&rt).as_deref(), Some("model-picker-search"));

        // List keys move through Models while focus stays in search.
        send_key(&mut rt, Key::Down, BARE);
        settled(&mut rt);
        assert_eq!(focused(&rt).as_deref(), Some("model-picker-search"));
        assert_eq!(
            rt.state
                .model
                .model_picker()
                .focused_model()
                .map(|m| m.id.as_str()),
            Some("claude-opus-4-6")
        );
        if platform == Platform::Mac {
            // ⌃P moves back up on Mac; ⌃N moves back down.
            send_key(&mut rt, Key::Command('p'), Mods { ctrl: true, ..BARE });
            settled(&mut rt);
            assert_eq!(
                rt.state
                    .model
                    .model_picker()
                    .focused_model()
                    .map(|m| m.id.as_str()),
                Some("claude-sonnet-4-6")
            );
            send_key(&mut rt, Key::Command('n'), Mods { ctrl: true, ..BARE });
            settled(&mut rt);
            assert_eq!(
                rt.state
                    .model
                    .model_picker()
                    .focused_model()
                    .map(|m| m.id.as_str()),
                Some("claude-opus-4-6")
            );
        }

        // Move back up to Sonnet 4.6 (which carries 2 options: Reasoning effort + Speed).
        send_key(&mut rt, Key::Up, BARE);
        settled(&mut rt);
        assert_eq!(
            rt.state
                .model
                .model_picker()
                .focused_model()
                .map(|m| m.id.as_str()),
            Some("claude-sonnet-4-6")
        );

        // Exact Tab order on Claude Sonnet (2 option rows + 1 posture group + Cancel + Use).
        let expected_tab_order = [
            "model-picker-option-0",
            "model-picker-option-1",
            "model-picker-posture-0",
            "model-picker-cancel",
            "model-picker-use",
        ];
        for expected in expected_tab_order {
            send_key(&mut rt, Key::Tab, BARE);
            settled(&mut rt);
            assert_eq!(
                focused(&rt).as_deref(),
                Some(expected),
                "{platform:?}: Tab lands on {expected}"
            );
        }

        // Shift+Tab back to posture group and step with arrow key.
        send_key(
            &mut rt,
            Key::Tab,
            Mods {
                shift: true,
                ..BARE
            },
        );
        send_key(
            &mut rt,
            Key::Tab,
            Mods {
                shift: true,
                ..BARE
            },
        );
        settled(&mut rt);
        assert_eq!(focused(&rt).as_deref(), Some("model-picker-posture-0"));
        send_key(&mut rt, Key::Right, BARE);
        settled(&mut rt);

        // Esc shuts with nothing applied and gives keys back to composer.
        send_key(&mut rt, Key::Escape, BARE);
        settled(&mut rt);
        assert!(!rt.state.model.model_picker().is_open());
        assert_eq!(focused(&rt).as_deref(), Some("composer"));
        assert_eq!(
            rt.state.model.agent_selection().map(|s| s.model.as_str()),
            Some("claude-sonnet-4-6")
        );
        assert!(
            asked(&mut replies).iter().all(|ask| !matches!(
                ask,
                Ask::Runtime(RuntimeRequest::UpdateApprovalPosture { .. })
            )),
            "{platform:?}: Esc sends no posture update"
        );

        // Re-open, step option + posture via Tab & arrows, press Return from posture -> Use applies both!
        send_chord(&mut rt, platform, 'm', true);
        settled(&mut rt);
        if let Some(req) = take_list_models_request(&mut replies) {
            hand(
                &mut rt,
                RuntimeEvent::ModelsRefreshed {
                    request: req,
                    catalog: catalog.clone(),
                },
            );
            settled(&mut rt);
        }

        send_key(&mut rt, Key::Tab, BARE); // option-0 (Reasoning effort)
        settled(&mut rt);
        assert_eq!(focused(&rt).as_deref(), Some("model-picker-option-0"));
        send_key(&mut rt, Key::Right, BARE); // medium -> high
        settled(&mut rt);

        send_key(&mut rt, Key::Tab, BARE); // option-1 (Fast mode)
        send_key(&mut rt, Key::Tab, BARE); // posture-0
        settled(&mut rt);
        assert_eq!(focused(&rt).as_deref(), Some("model-picker-posture-0"));
        send_key(&mut rt, Key::Down, BARE); // FollowSetting -> Default
        send_key(&mut rt, Key::Down, BARE); // Default -> AcceptEdits
        settled(&mut rt);

        send_key(&mut rt, Key::Enter, BARE);
        settled(&mut rt);
        assert!(!rt.state.model.model_picker().is_open());
        assert_eq!(focused(&rt).as_deref(), Some("composer"));
        assert!(
            text_of(&rt, "composer-agent-selection").contains("High"),
            "{platform:?}: Return applied staged option"
        );
        assert!(
            asked(&mut replies).iter().any(|ask| matches!(
                ask,
                Ask::Runtime(RuntimeRequest::UpdateApprovalPosture {
                    request: UpdateApprovalPostureRequest {
                        posture: Some(ApprovalPosture::Claude {
                            permission_mode: ClaudePermissionMode::AcceptEdits,
                        }),
                    },
                    ..
                })
            )),
            "{platform:?}: Return applied staged posture"
        );

        // Codex Session: Tab walks BOTH posture dimension groups in order.
        let s2 = fixtures::session();
        open_session_with(
            &mut rt,
            fixtures::snapshot(&s2, "Tab order Codex"),
            codex_selection("gpt-5.4", "medium"),
            Some(SessionApprovalPosture {
                value: ApprovalPosture::Codex {
                    approval_policy: CodexApprovalPolicy::OnRequest,
                    sandbox_mode: CodexSandboxMode::WorkspaceWrite,
                },
                pinned: false,
                application: ApprovalPostureApplication::Applied,
            }),
        );
        send_chord(&mut rt, platform, 'm', true);
        settled(&mut rt);
        if let Some(req) = take_list_models_request(&mut replies) {
            hand(
                &mut rt,
                RuntimeEvent::ModelsRefreshed {
                    request: req,
                    catalog,
                },
            );
            settled(&mut rt);
        }
        let codex_tabs = [
            "model-picker-option-0",
            "model-picker-posture-0",
            "model-picker-posture-1",
            "model-picker-cancel",
            "model-picker-use",
        ];
        for expected in codex_tabs {
            send_key(&mut rt, Key::Tab, BARE);
            settled(&mut rt);
            assert_eq!(
                focused(&rt).as_deref(),
                Some(expected),
                "{platform:?}: Codex Tab lands on {expected}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Criterion 10: Routing Tier, Reroute, Actual Model that differs, and catalog
// loading or failed say what the TUI says for each.
// ---------------------------------------------------------------------------

#[test]
fn routing_tier_reroute_actual_model_and_catalog_loading_or_failed_match_tui_wording() {
    let (mut rt, _replies) = attached_window(Platform::Mac);
    let mut catalog = fresh_catalog_all_providers();
    // Give Copilot a Sonnet 4.6 model entry so Actual Model / Reroute resolve to its display name.
    let claude_sonnet = catalog
        .providers
        .iter()
        .find(|p| p.provider == ProviderId::new("claude"))
        .and_then(|p| p.models.first())
        .cloned()
        .expect("sample catalog has Claude Sonnet");
    if let Some(copilot) = catalog
        .providers
        .iter_mut()
        .find(|p| p.provider == ProviderId::new("copilot"))
    {
        let mut routed = claude_sonnet;
        routed.provider = ProviderId::new("copilot");
        routed.is_default = false;
        copilot.models.push(routed);
    }
    deliver_catalog(&mut rt, catalog.clone());

    // Routing Tier: default tier goes unsaid ("Copilot · Auto"); non-default ("High") is shown.
    let s1 = fixtures::session();
    let mut copilot_sel = AgentSelection {
        provider: ProviderId::new("copilot"),
        model: ModelId::new("auto"),
        options: Vec::new(),
    };
    let mut snap = fixtures::snapshot(&s1, "Routing & Reroute");
    let mut completed_turn = fixtures::turn(TurnStatus::Completed);
    completed_turn.agent = Some(AgentIdentity {
        agent: AgentId::new("agent"),
        selection: copilot_sel.clone(),
    });
    let turn_id = completed_turn.id;
    snap.turns.push(completed_turn);
    fixtures::say(
        &mut snap,
        turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Check this diff",
    );

    let route = RouteDecision::Chosen {
        steps: vec![RouteStep {
            action: RouteAction::Works,
            model: ModelId::new("claude-sonnet-4-6"),
        }],
    };
    fixtures::act(
        &mut snap,
        Activity::Route {
            id: ActivityId::new(),
            turn_id,
            decision: route.clone(),
        },
    );
    let reroute = Reroute {
        provider: ProviderId::new("copilot"),
        from: Some(ModelId::new("auto")),
        to: ModelId::new("claude-sonnet-4-6"),
        reason: Some("rate limit".to_owned()),
    };
    fixtures::act(
        &mut snap,
        Activity::Reroute {
            id: ActivityId::new(),
            turn_id,
            reroute: reroute.clone(),
        },
    );
    let msg_id = fixtures::say(
        &mut snap,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Looks good.",
    );
    if let Some(message) = snap.messages.iter_mut().find(|m| m.id == msg_id) {
        message.model = Some(ModelAttribution {
            provider: ProviderId::new("copilot"),
            selected: ModelId::new("auto"),
            actual: ModelId::new("claude-sonnet-4-6"),
        });
    }

    open_session_with(
        &mut rt,
        snap,
        copilot_sel.clone(),
        Some(SessionApprovalPosture {
            value: ApprovalPosture::Copilot {
                permissions: CopilotPermissions::Ask,
            },
            pinned: false,
            application: ApprovalPostureApplication::Applied,
        }),
    );

    assert_eq!(
        text_of(&rt, "composer-agent-selection"),
        "Copilot · Auto · Standard"
    );
    assert_eq!(text_of(&rt, "composer-agent-posture"), "Ask each time");

    let transcript = all_text(&rt);
    // Actual Model heading differs from selected Model -> "Auto · Sonnet 4.6"
    assert!(
        transcript.contains("Auto · Sonnet 4.6"),
        "differing Actual Model renders TUI heading: {transcript}"
    );
    // Route and Reroute sentences match TUI wording.
    let expected_route = route.sentence(|_| "Copilot".to_owned());
    let expected_reroute = reroute.sentence(
        |_| "Copilot".to_owned(),
        |id| {
            if id.as_str() == "auto" {
                "Auto".to_owned()
            } else {
                "Sonnet 4.6".to_owned()
            }
        },
    );
    assert!(
        transcript.contains(&expected_route),
        "Route sentence matches TUI: expected {expected_route:?} in {transcript}"
    );
    assert!(
        transcript.contains(&expected_reroute),
        "Reroute sentence matches TUI: expected {expected_reroute:?} in {transcript}"
    );

    // Selecting non-default Routing Tier ("hydrafusion" -> "High") adds it to the reading.
    copilot_sel.options.push(ModelOptionSelection {
        id: ModelOptionId::new("routing_tier"),
        value: ModelOptionValue::Select {
            choice: ModelOptionChoiceId::new("hydrafusion"),
        },
    });
    rt.update(move |w, _| {
        w.apply(shaman_client_model::entrance::ClientEvent::Reader(
            shaman_client_model::entrance::ReaderAct::ChooseAgentSelection(copilot_sel),
        ));
    });
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, "composer-agent-selection"),
        "Copilot · Auto · High"
    );

    // Catalog loading & failed wordings match TUI ("Loading models…" and "Retry …").
    let (mut rt_fresh, mut fresh_replies) = attached_window(Platform::Mac);
    let _ = asked(&mut fresh_replies);
    press(&mut rt_fresh, "composer-agent-reading");
    settled(&mut rt_fresh);
    assert_eq!(text_of(&rt_fresh, "model-picker-loading"), LOADING_MODELS);

    let req = take_list_models_request(&mut fresh_replies)
        .expect("opening empty picker requests ListModels");
    hand(
        &mut rt_fresh,
        RuntimeEvent::ModelListingFailed {
            request: req,
            error: "server timed out".to_owned(),
        },
    );
    settled(&mut rt_fresh);
    let failed_text = all_text(&rt_fresh);
    assert!(
        failed_text.contains("Retry") && failed_text.contains("server timed out"),
        "catalog failure presents retry row with reason: {failed_text}"
    );

    // Provider-level failure inside a catalog snapshot.
    press(&mut rt_fresh, "model-picker-retry-catalog");
    settled(&mut rt_fresh);
    let req2 = take_list_models_request(&mut fresh_replies)
        .expect("retrying failed catalog sends ListModels");
    hand(
        &mut rt_fresh,
        RuntimeEvent::ModelsRefreshed {
            request: req2,
            catalog: ModelCatalog {
                providers: vec![ProviderModelCatalog {
                    provider: ProviderId::new("claude"),
                    display_name: "Claude".to_owned(),
                    models: Vec::new(),
                    status: ProviderCatalogStatus::Failed {
                        message: "auth token expired".to_owned(),
                    },
                    approval_posture: None,
                }],
            },
        },
    );
    settled(&mut rt_fresh);
    assert!(all_text(&rt_fresh).contains("Retry Claude: auth token expired"));
}

// ---------------------------------------------------------------------------
// Criterion 11: Narrow viewport collapse and headless scenes.
// ---------------------------------------------------------------------------

#[test]
fn narrow_viewport_collapses_columns_and_all_new_scenes_render() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let catalog = fresh_catalog_all_providers();
    deliver_catalog(&mut rt, catalog.clone());
    press(&mut rt, "composer-agent-reading");
    settled(&mut rt);
    if let Some(req) = take_list_models_request(&mut replies) {
        hand(
            &mut rt,
            RuntimeEvent::ModelsRefreshed {
                request: req,
                catalog,
            },
        );
        settled(&mut rt);
    }

    // Default 1280x800 uses two columns.
    assert!(find(&rt, "model-picker-columns").is_some());
    assert!(find(&rt, "model-picker-stacked").is_none());

    // Shrinking viewport under 640pt collapses into one stacked column.
    rt.set_viewport((560.0, 800.0), 2.0);
    settled(&mut rt);
    assert!(find(&rt, "model-picker-stacked").is_some());
    assert!(find(&rt, "model-picker-columns").is_none());

    // Widening back restores two columns.
    rt.set_viewport((960.0, 800.0), 2.0);
    settled(&mut rt);
    assert!(find(&rt, "model-picker-columns").is_some());
    assert!(find(&rt, "model-picker-stacked").is_none());

    // Every new headless scene poses cleanly.
    for (name, expected_key) in [
        ("model-picker", "model-picker-columns"),
        ("model-picker-landing", "model-picker-columns"),
        ("model-picker-narrow", "model-picker-stacked"),
        ("model-picker-loading", "model-picker-loading"),
        (
            "model-picker-unknown-posture",
            "model-picker-posture-unknown-notice",
        ),
    ] {
        let Opened { mut rt, .. } = Opening::new().open();
        pose(&mut rt, name);
        settled(&mut rt);
        assert!(
            find(&rt, expected_key).is_some(),
            "scene {name:?} should render {expected_key:?}"
        );
    }
}

#[test]
fn remote_becoming_unreachable_while_picker_open_shows_single_banner_after_grace() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let remote = Outlook::Remote("studio".to_owned());
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: remote.clone(),
            event: ManagedEvent::ModelCatalog(fresh_catalog_all_providers()),
        },
    );
    rt.update({
        let remote = remote.clone();
        move |w, _| w.turn_outlook(remote)
    });
    settled(&mut rt);
    let _ = asked(&mut replies);

    press(&mut rt, "composer-agent-reading");
    settled(&mut rt);
    assert!(rt.state.model.model_picker().is_open());
    let _ = asked(&mut replies);

    // Remote starts recovering (inside 1s grace): no banner yet.
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: remote.clone(),
            event: ManagedEvent::Recovering(RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_millis(50),
                unreachable: None,
            }),
        },
    );
    settled(&mut rt);
    let banners_during_grace = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.key.as_deref() == Some("model-picker-unreachable"))
        .count();
    assert_eq!(
        banners_during_grace, 0,
        "unreachable banner must respect the 1-second grace"
    );

    // Pressing Return inside the 1-second grace ends grace immediately and reveals the dialog's single
    // unreachable banner without closing the picker or sending an update.
    send_key(&mut rt, Key::Enter, BARE);
    settled(&mut rt);
    assert!(rt.state.model.model_picker().is_open());
    assert!(asked(&mut replies).is_empty());
    let banners_after_return = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.key.as_deref() == Some("model-picker-unreachable"))
        .count();
    assert_eq!(
        banners_after_return, 1,
        "pressing Return inside 1s grace reveals exactly one unreachable banner"
    );

    // Grace elapsing afterwards keeps exactly ONE banner keyed "model-picker-unreachable".
    hand(&mut rt, RuntimeEvent::GraceElapsed(remote));
    settled(&mut rt);
    let banners_after_grace = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.key.as_deref() == Some("model-picker-unreachable"))
        .count();
    assert_eq!(
        banners_after_grace, 1,
        "dialog must draw exactly one unreachable banner, never a duplicate"
    );
    assert!(is_disabled(&rt, "model-picker-use"));
}

#[test]
fn slash_commands_handle_unbuilt_unreachable_grace_and_provisional_session_cleanly() {
    // 1. Unbuilt known bare & text-taking slash commands (/settings, /rename ..., /move ...)
    // never fall through as literal user Prompts; /compact dispatches CompactSession cleanly.
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let _ = asked(&mut replies);
    // On Landing: /compact is refused on the composer line and keeps the draft.
    send_text(&mut rt, "/compact");
    send_key(&mut rt, Key::Enter, BARE);
    settled(&mut rt);
    assert_eq!(rt.state.composer.text, "/compact");
    assert!(find(&rt, "composer-line").is_some());
    assert!(
        asked(&mut replies).is_empty(),
        "/compact on Landing sends nothing"
    );

    let s1 = fixtures::session();
    open_session_with(
        &mut rt,
        fixtures::snapshot(&s1, "Slash safety"),
        claude_selection("claude-sonnet-4-6", "medium"),
        None,
    );
    let _ = asked(&mut replies);

    for unbuilt in ["/settings", "/rename New title", "/move /tmp"] {
        rt.state.composer.text.clear();
        rt.update(|w, _| {
            let key = w.model.draft_in_view();
            w.model.drafts_mut().draft_mut(key).clear();
            w.hand_draft_over(crate::composer::Caret::End);
        });
        settled(&mut rt);
        send_text(&mut rt, unbuilt);
        send_key(&mut rt, Key::Enter, BARE);
        settled(&mut rt);
        let sent = asked(&mut replies);
        assert!(
            sent.is_empty(),
            "unbuilt slash command {unbuilt:?} must never be submitted as a user Prompt: {sent:?}"
        );
    }

    // In an open Session: /compact and /compact <instructions> dispatch CompactSession (not AdmitPrompt)
    // and clear the draft.
    for (draft, expected_instructions) in [
        ("/compact", None),
        ("/compact keep API notes", Some("keep API notes")),
    ] {
        rt.update(|w, _| {
            let key = w.model.draft_in_view();
            w.model.drafts_mut().draft_mut(key).clear();
            w.hand_draft_over(crate::composer::Caret::End);
        });
        settled(&mut rt);
        send_text(&mut rt, draft);
        send_key(&mut rt, Key::Enter, BARE);
        settled(&mut rt);
        assert!(
            rt.state.composer.text.is_empty(),
            "{draft:?} clears composer draft after dispatching CompactSession"
        );
        let sent = asked(&mut replies);
        assert!(
            sent.iter().any(|ask| matches!(
                ask,
                Ask::Model(shaman_client_model::entrance::ClientTransition::CompactSession { request, .. })
                    if request.instructions.as_deref() == expected_instructions
            )),
            "{draft:?} dispatches CompactSession with instructions={expected_instructions:?}: {sent:?}"
        );
        assert!(
            sent.iter().all(|ask| !matches!(
                ask,
                Ask::Model(shaman_client_model::entrance::ClientTransition::AdmitPrompt { .. })
            )),
            "{draft:?} must never be sent as AdmitPrompt: {sent:?}"
        );
    }

    // 2. Submitting /models on an unreachable Remote INSIDE the 1-second grace ends grace immediately
    // and keeps the draft.
    let (mut rt_remote, mut remote_replies) = attached_window(Platform::Mac);
    let remote = Outlook::Remote("devbox".to_owned());
    hand(
        &mut rt_remote,
        RuntimeEvent::Catalog {
            origin: remote.clone(),
            event: ManagedEvent::Recovering(RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_millis(50),
                unreachable: None,
            }),
        },
    );
    rt_remote.update({
        let remote = remote.clone();
        move |w, _| w.turn_outlook(remote)
    });
    settled(&mut rt_remote);
    let _ = asked(&mut remote_replies);
    assert!(
        rt_remote
            .state
            .model
            .connection()
            .presented_recovery(&remote)
            .is_none(),
        "still inside 1s grace before submitting /models"
    );

    send_text(&mut rt_remote, "/models");
    send_key(&mut rt_remote, Key::Enter, BARE);
    settled(&mut rt_remote);
    assert!(!rt_remote.state.model.model_picker().is_open());
    assert!(
        rt_remote
            .state
            .model
            .connection()
            .presented_recovery(&remote)
            .is_some(),
        "submitting /models inside 1s grace ends grace immediately"
    );
    assert_eq!(rt_remote.state.composer.text, "/models");

    // 3. Submitting /models while a Provisional Session is standing refuses cleanly without clearing draft.
    let (mut rt_prov, mut prov_replies) = attached_window(Platform::Mac);
    deliver_catalog(&mut rt_prov, fresh_catalog_all_providers());
    send_text(&mut rt_prov, "Begin a new session");
    send_key(&mut rt_prov, Key::Enter, BARE);
    settled(&mut rt_prov);
    assert!(
        rt_prov.state.model.provisional().is_some(),
        "first Landing prompt enters Provisional Session"
    );
    let _ = asked(&mut prov_replies);

    send_text(&mut rt_prov, "/models");
    send_key(&mut rt_prov, Key::Enter, BARE);
    settled(&mut rt_prov);
    assert!(!rt_prov.state.model.model_picker().is_open());
    assert_eq!(
        rt_prov.state.composer.text, "/models",
        "/models during a Provisional Session must not silently clear the draft"
    );
    assert!(find(&rt_prov, "composer-line").is_some());
}

#[test]
fn posture_only_use_succeeds_while_catalog_is_loading_in_open_session() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    // Open a Claude Session WITHOUT delivering any catalog yet (catalog stays loading).
    let s1 = fixtures::session();
    open_session_with(
        &mut rt,
        fixtures::snapshot(&s1, "Posture while loading"),
        claude_selection("claude-sonnet-4-6", "medium"),
        Some(SessionApprovalPosture {
            value: ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::Default,
            },
            pinned: false,
            application: ApprovalPostureApplication::Applied,
        }),
    );
    let _ = asked(&mut replies);

    press(&mut rt, "composer-agent-reading");
    settled(&mut rt);
    assert_eq!(text_of(&rt, "model-picker-loading"), LOADING_MODELS);
    assert!(is_disabled(&rt, "model-picker-use"));
    let _ = asked(&mut replies);

    // Choose Accept edits while catalog is still loading -> Use enables and commits posture alone!
    press(&mut rt, "model-picker-posture-row-0-1");
    settled(&mut rt);
    assert!(!is_disabled(&rt, "model-picker-use"));
    press(&mut rt, "model-picker-use");
    settled(&mut rt);
    assert!(!rt.state.model.model_picker().is_open());
    let sent = asked(&mut replies);
    assert!(
        sent.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::UpdateApprovalPosture {
                request: UpdateApprovalPostureRequest {
                    posture: Some(ApprovalPosture::Claude {
                        permission_mode: ClaudePermissionMode::AcceptEdits,
                    }),
                },
                ..
            })
        )),
        "Use commits posture alone while catalog is loading: {sent:?}"
    );
}
