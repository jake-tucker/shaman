//! What the TUI offers of a Session's Provider follows what the Provider's
//! catalog declares it can do (ADR-0091): a Provider taking no steer has a
//! working Turn's Prompts queue and offers no steer of one queued, one that
//! cannot Move a Session leaves `/move` refused, one taking no images
//! refuses a pasted image naming itself, and a Landing draft turned to such
//! a Provider keeps its image under a standing warning.

use crossterm::event::{KeyCode, KeyModifiers};
use shaman::{
    managed_client::{ManagedEvent, SessionEvent},
    protocol::{
        AgentSelection, ModelAvailability, ModelCatalog, ModelDescriptor, ModelDetails, ModelId,
        ModelOptionDescriptor, ModelOptionId, ModelOptionKind, ModelOptionRole, Prompt,
        PromptDelivery, PromptOrder, PromptStatus, ProviderCapabilities, ProviderCatalogStatus,
        ProviderId, ProviderKind, ProviderModelCatalog, SessionRevision, SessionSnapshot,
    },
    tui::{Application, ApplicationEvent, ApplicationTransition, ClipboardRead, CommandId},
};
use shaman_client_model::client::CANNOT_MOVE;

use crate::tui_rendering::{
    image_paste::{
        answer_read, composer_row, descriptor, paste_image, png, press, read_clipboard, submit,
    },
    support::{
        connected_application, enter_active_session, enter_session, invoke,
        rendered_application_rows, rendered_application_rows_at, type_terminal_text, workspace_dir,
    },
};

fn gemini_model() -> ModelDescriptor {
    let toggle = |id: &str, label: &str, role| ModelOptionDescriptor {
        id: ModelOptionId::new(id),
        label: label.to_owned(),
        description: None,
        role,
        kind: ModelOptionKind::Toggle { default: false },
    };
    ModelDescriptor {
        id: ModelId::new("gemini-pro"),
        provider: ProviderId::new("gemini"),
        display_name: "Gemini Pro".to_owned(),
        description: String::new(),
        is_default: true,
        availability: ModelAvailability::Available,
        options: vec![
            toggle("thinking", "Thinking", ModelOptionRole::ReasoningEffort),
            toggle("mode", "Plan mode", ModelOptionRole::Mode),
        ],
        details: ModelDetails::default(),
    }
}

/// This machine's Server lists Gemini as an ACP Provider declaring
/// `capabilities`.
fn hear_gemini(application: &mut Application, capabilities: ProviderCapabilities) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::ModelCatalog(
            ModelCatalog {
                providers: vec![ProviderModelCatalog {
                    provider: ProviderId::new("gemini"),
                    display_name: "Gemini".to_owned(),
                    models: vec![gemini_model()],
                    status: ProviderCatalogStatus::Fresh,
                    approval_posture: None,
                    kind: Some(ProviderKind::Acp),
                    capabilities: Some(capabilities),
                }],
            },
        )))
        .expect("hear the catalog");
}

/// `snapshot` a revision on, conversing with Gemini.
fn on_gemini(application: &mut Application, mut snapshot: SessionSnapshot) -> SessionSnapshot {
    snapshot.revision = SessionRevision(snapshot.revision.0 + 1);
    snapshot.session.agent_selection = Some(AgentSelection {
        provider: ProviderId::new("gemini"),
        model: ModelId::new("gemini-pro"),
        options: Vec::new(),
    });
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
            snapshot.clone(),
        )))
        .expect("land the session on gemini");
    snapshot
}

fn screen(application: &Application) -> String {
    rendered_application_rows(application).join("\n")
}

/// What a terminal wide enough for the whole composer line draws.
fn wide(application: &Application) -> String {
    rendered_application_rows_at(application, 160, 30).join("\n")
}

#[test]
fn a_prompt_to_a_working_turn_of_a_provider_taking_no_steer_is_queued_and_never_steers() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let (_, snapshot, _) = enter_active_session(&mut application, workspace.path());
    let snapshot = on_gemini(&mut application, snapshot);
    hear_gemini(
        &mut application,
        ProviderCapabilities {
            supports_steer: false,
            ..ProviderCapabilities::default()
        },
    );

    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "and also".to_owned(),
        )))
        .expect("write a prompt");
    let ApplicationTransition::AdmitPrompt { request, .. } = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("send it")
    else {
        panic!("a prompt written in a working session asks for its admission");
    };
    assert_eq!(request.delivery, PromptDelivery::Queue);

    // Once it waits in the queue, managing the queue offers no steer.
    let mut held = snapshot.clone();
    held.revision = SessionRevision(snapshot.revision.0 + 1);
    held.prompts.push(Prompt {
        id: request.prompt.id,
        text: request.prompt.text,
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: PromptDelivery::Queue,
        admission_order: PromptOrder(held.prompts.len() as u64 + 1),
        status: PromptStatus::Pending,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    });
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(held)))
        .expect("the prompt waits");
    invoke(
        &mut application,
        shaman::tui::SemanticCommandId::QueuedPromptsOpen,
    );
    let drawn = screen(&application);
    assert!(drawn.contains(" Pending · "), "{drawn}");
    assert!(!drawn.contains("steer ·"), "no steer is offered: {drawn}");
    assert!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::PromoteSelectedPrompt))
            .is_ok_and(|transition| !matches!(
                transition,
                ApplicationTransition::PromotePrompt { .. }
            )),
        "nothing is promoted"
    );
    let drawn = screen(&application);
    assert!(
        drawn.contains("Gemini takes no steer, so queued prompts wait for the turn to end"),
        "{drawn}"
    );
}

#[test]
fn move_is_refused_on_a_session_whose_provider_cannot_move_one() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let (_, snapshot) = enter_session(&mut application, workspace.path());
    on_gemini(&mut application, snapshot);
    hear_gemini(
        &mut application,
        ProviderCapabilities {
            supports_move: false,
            ..ProviderCapabilities::default()
        },
    );

    let transition = invoke(
        &mut application,
        shaman::tui::SemanticCommandId::SessionMove,
    );
    assert!(
        matches!(transition, ApplicationTransition::Continue),
        "{transition:?}"
    );
    let drawn = screen(&application);
    assert!(drawn.contains(CANNOT_MOVE), "{drawn}");
}

#[test]
fn a_pasted_image_is_refused_naming_a_provider_that_takes_none() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let (_, snapshot) = enter_session(&mut application, workspace.path());
    on_gemini(&mut application, snapshot);
    hear_gemini(
        &mut application,
        ProviderCapabilities {
            supports_image_attachments: false,
            ..ProviderCapabilities::default()
        },
    );

    let paste = read_clipboard(&mut application);
    let transition = answer_read(
        &mut application,
        paste,
        ClipboardRead::Image { png: png("shot") },
    );
    assert!(
        !matches!(transition, ApplicationTransition::UploadAttachment { .. }),
        "nothing is uploaded: {transition:?}"
    );
    let drawn = screen(&application);
    assert!(
        drawn.contains("Gemini takes no images, so this one can't be attached"),
        "{drawn}"
    );
    assert!(!drawn.contains("[Image 1]"), "{drawn}");
}

fn codex_model() -> ModelDescriptor {
    ModelDescriptor {
        id: ModelId::new("gpt-test"),
        provider: ProviderId::new("codex"),
        display_name: "GPT Test".to_owned(),
        description: String::new(),
        is_default: true,
        availability: ModelAvailability::Available,
        options: Vec::new(),
        details: ModelDetails::default(),
    }
}

/// This machine's Server lists Codex, taking images, beside Gemini, taking
/// none.
fn codex_and_imageless_gemini() -> ModelCatalog {
    ModelCatalog {
        providers: vec![
            ProviderModelCatalog {
                provider: ProviderId::new("codex"),
                display_name: "Codex".to_owned(),
                models: vec![codex_model()],
                status: ProviderCatalogStatus::Fresh,
                approval_posture: None,
                kind: Some(ProviderKind::Native),
                capabilities: None,
            },
            ProviderModelCatalog {
                provider: ProviderId::new("gemini"),
                display_name: "Gemini".to_owned(),
                models: vec![gemini_model()],
                status: ProviderCatalogStatus::Fresh,
                approval_posture: None,
                kind: Some(ProviderKind::Acp),
                capabilities: Some(ProviderCapabilities {
                    supports_image_attachments: false,
                    ..ProviderCapabilities::default()
                }),
            },
        ],
    }
}

/// Chooses the Model `named` for the Landing from the Model picker, the
/// catalog listed as `catalog`, taking its options as they stand.
fn choose_on_landing(application: &mut Application, catalog: &ModelCatalog, named: &str) {
    let ApplicationTransition::ListModels(request) =
        invoke(application, shaman::tui::SemanticCommandId::ModelList)
    else {
        panic!("the model picker asks for the catalog");
    };
    application
        .handle_event(ApplicationEvent::ModelsListed {
            request,
            catalog: catalog.clone(),
        })
        .expect("list the models");
    type_terminal_text(application, named);
    let mut transition = press(application, KeyCode::Enter, KeyModifiers::NONE);
    if !matches!(
        transition,
        ApplicationTransition::ConfirmLandingAgentSelection(_)
    ) {
        // A Model with options opens them: take them as they stand.
        transition = press(application, KeyCode::Enter, KeyModifiers::CONTROL);
    }
    let ApplicationTransition::ConfirmLandingAgentSelection(selection) = transition else {
        panic!("choosing {named} confirms the Landing's selection: {transition:?}");
    };
    // The Server takes it, as the next choice waits on.
    application
        .handle_event(ApplicationEvent::LandingAgentSelectionConfirmed(selection))
        .expect("the server confirms the selection");
}

#[test]
fn a_landing_turned_to_a_provider_taking_no_images_keeps_its_image_under_a_standing_warning() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let catalog = codex_and_imageless_gemini();
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::ModelCatalog(
            catalog.clone(),
        )))
        .expect("hear the catalog");
    choose_on_landing(&mut application, &catalog, "GPT Test");
    paste_image(&mut application, "shot", descriptor("shot", 640, 480, 1));
    type_terminal_text(&mut application, "Look at this");
    assert!(composer_row(&application).contains("[Image 1]"));

    choose_on_landing(&mut application, &catalog, "Gemini Pro");
    let warning = "Gemini takes no images; remove the image or switch provider";
    assert!(
        wide(&application).contains(warning),
        "{}",
        wide(&application)
    );
    assert!(
        !matches!(
            submit(&mut application, CommandId::SubmitSteer),
            ApplicationTransition::CreateSession(_)
        ),
        "the draft is not sent"
    );
    assert!(
        composer_row(&application).contains("[Image 1]"),
        "the image stays"
    );
    assert!(wide(&application).contains(warning));

    choose_on_landing(&mut application, &catalog, "GPT Test");
    assert!(
        !wide(&application).contains(warning),
        "{}",
        wide(&application)
    );
    assert!(composer_row(&application).contains("[Image 1]"));
}
