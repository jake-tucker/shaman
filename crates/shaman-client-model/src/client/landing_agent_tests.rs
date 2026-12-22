//! Which Agent the Landing begins with, on whichever machine it stands: the
//! one last chosen, where that machine offers it, and its own default where
//! it does not.

use shaman_protocol::{
    AgentSelection, ApprovalPosture, ClaudePermissionMode, LandingChoice, LandingMemory,
    ModelAvailability, ModelDescriptor, ModelId, ModelOptionChoice, ModelOptionChoiceId,
    ModelOptionDescriptor, ModelOptionId, ModelOptionKind, ModelOptionRole, ModelOptionSelection,
    ModelOptionValue, NewSessionAgent, Origin, PeerGrantPreset, PostureCeiling, PromptDelivery,
    ProviderCatalogStatus, ProviderId, ProviderModelCatalog, ResolvedWorkspace,
};

use super::{AgentInView, ClientModel};
use crate::{
    entrance::{ClientEvent, ClientTransition, ReaderAct},
    events::ManagedEvent,
    fixtures::{
        act, answer_new_session_agent, apply, catalog, hear_catalog, hear_offered, intent, listed,
        model, model_of, open_landing, open_on, own_lifecycle, paired, root, snapshot, studio,
        write,
    },
};

fn effort(level: &str) -> ModelOptionSelection {
    ModelOptionSelection {
        id: ModelOptionId::new("effort"),
        value: ModelOptionValue::Select {
            choice: ModelOptionChoiceId::new(level),
        },
    }
}

fn selection(provider: &str, model: &str) -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new(provider),
        model: ModelId::new(model),
        options: Vec::new(),
    }
}

/// A Model, the first of a Provider its default, taking the efforts given.
fn descriptor(provider: &str, model: &str, is_default: bool, efforts: &[&str]) -> ModelDescriptor {
    ModelDescriptor {
        is_default,
        options: efforts
            .first()
            .map(|default| ModelOptionDescriptor {
                id: ModelOptionId::new("effort"),
                label: "Effort".to_owned(),
                description: None,
                role: ModelOptionRole::ReasoningEffort,
                kind: ModelOptionKind::Select {
                    default: ModelOptionChoiceId::new(*default),
                    choices: efforts
                        .iter()
                        .map(|effort| ModelOptionChoice {
                            id: ModelOptionChoiceId::new(*effort),
                            label: (*effort).to_owned(),
                            description: None,
                            availability: ModelAvailability::Available,
                        })
                        .collect(),
                },
            })
            .into_iter()
            .collect(),
        ..model_of(provider, model)
    }
}

fn listing(
    provider: &str,
    status: ProviderCatalogStatus,
    models: Vec<ModelDescriptor>,
) -> ProviderModelCatalog {
    ProviderModelCatalog {
        models,
        status,
        ..listed(provider, provider, None, None)
    }
}

fn claude_only() -> Vec<ProviderModelCatalog> {
    vec![listing(
        "claude",
        ProviderCatalogStatus::Fresh,
        vec![descriptor("claude", "opus", true, &["low", "high"])],
    )]
}

fn choose(model: &mut ClientModel, chosen: AgentSelection) -> ClientTransition {
    act(model, ReaderAct::ChooseAgentSelection(chosen)).transition
}

fn remembered(model: &mut ClientModel, chosen: AgentSelection) {
    own_lifecycle(
        model,
        ManagedEvent::LandingMemory(Box::new(LandingMemory {
            agent_selection: Some(chosen),
            ..LandingMemory::default()
        })),
    );
}

const LOADING: &str = "The models are still loading; this waits until their server answers";

/// Submits a Prompt from the Landing, standing in a directory of its own.
fn send(model: &mut ClientModel) -> ClientTransition {
    model.adopt_landing(ResolvedWorkspace::directory(root().to_path_buf()));
    write(model, "mend the gate");
    let landing = model.landing_place();
    let delivery = PromptDelivery::Steer;
    act(model, ReaderAct::Submit { delivery, landing }).transition
}

/// The Agent Selection a Session begun from the Landing now is asked for with.
fn created(model: &mut ClientModel) -> Option<AgentSelection> {
    match send(&mut model.clone()) {
        ClientTransition::CreateSession { request, .. } => request.agent_selection,
        other => panic!("expected a session to be asked for, got {other:?}"),
    }
}

/// Moves the Landing to studio, whose Server answers.
fn to_studio(model: &mut ClientModel) {
    own_lifecycle(
        model,
        ManagedEvent::Remotes(vec![paired("studio", "studio-fp")]),
    );
    act(model, ReaderAct::MoveLanding(studio()));
}

#[test]
fn a_choice_on_the_landing_stands_at_once_and_is_remembered_whichever_machine_it_is_made_on() {
    let mut model = model();
    for (origin, chosen) in [
        (Origin::Local, selection("codex", "fast")),
        (studio(), selection("codex", "deep")),
    ] {
        act(&mut model, ReaderAct::MoveLanding(origin));
        assert_eq!(
            choose(&mut model, chosen.clone()),
            ClientTransition::RememberLandingChoice(LandingChoice::AgentSelection(chosen.clone()))
        );
        assert_eq!(model.landing_agent_selection(), Some(chosen));
    }
    act(&mut model, ReaderAct::MoveLanding(Origin::Local));
    assert_eq!(
        model.landing_agent_selection(),
        Some(selection("codex", "deep")),
        "one selection for every machine"
    );
}

#[test]
fn a_choice_that_could_not_be_remembered_is_said_and_stands() {
    let mut model = model();
    choose(&mut model, selection("codex", "fast"));

    apply(
        &mut model,
        ClientEvent::LandingChoiceNotRemembered("the disk is full".to_owned()),
    );

    assert_eq!(
        model.landing_agent_selection(),
        Some(selection("codex", "fast"))
    );
    assert_eq!(
        model.composer_line(),
        Some("Your choice won't be remembered: the disk is full")
    );
}

#[test]
fn what_is_remembered_is_taken_once_as_the_client_opens_and_never_over_a_choice_made_here() {
    let mut opened = model();
    remembered(&mut opened, selection("codex", "fast"));
    assert_eq!(
        opened.landing_agent_selection(),
        Some(selection("codex", "fast"))
    );
    remembered(&mut opened, selection("codex", "anothers"));
    assert_eq!(
        opened.landing_agent_selection(),
        Some(selection("codex", "fast")),
        "a reconnect moves nothing"
    );

    let mut quick = model();
    choose(&mut quick, selection("codex", "deep"));
    remembered(&mut quick, selection("codex", "fast"));
    assert_eq!(
        quick.landing_agent_selection(),
        Some(selection("codex", "deep"))
    );
}

#[test]
fn a_machine_without_the_model_begins_with_its_own_default_and_the_choice_comes_back() {
    let mut model = model();
    let fast = AgentSelection {
        options: vec![effort("high")],
        ..selection("codex", "fast")
    };
    hear_catalog(
        &mut model,
        &Origin::Local,
        vec![listing(
            "codex",
            ProviderCatalogStatus::Fresh,
            vec![descriptor("codex", "fast", true, &["low", "high"])],
        )],
    );
    choose(&mut model, fast.clone());

    hear_catalog(&mut model, &studio(), claude_only());
    act(&mut model, ReaderAct::MoveLanding(studio()));
    assert_eq!(
        model.agent_in_view(),
        AgentInView::NotKnown,
        "its catalog's default is not claimed for it"
    );
    let opus = selection("claude", "opus");
    answer_new_session_agent(&mut model, Some(NewSessionAgent::Agent(opus.clone())));
    assert_eq!(model.agent_in_view(), AgentInView::Selected(opus));
    assert_eq!(model.new_session_agent_wanted(), None, "it is asked once");
    assert_eq!(created(&mut model), None, "that server chooses");

    act(&mut model, ReaderAct::MoveLanding(Origin::Local));
    assert_eq!(model.landing_agent_selection(), Some(fast));
}

#[test]
fn a_provider_turned_off_or_listing_no_such_model_does_not_offer_it() {
    for theirs in [
        listing("codex", ProviderCatalogStatus::Disabled, Vec::new()),
        listing(
            "codex",
            ProviderCatalogStatus::Fresh,
            vec![descriptor("codex", "other", false, &[])],
        ),
    ] {
        let mut model = model();
        choose(&mut model, selection("codex", "fast"));
        let mut providers = claude_only();
        providers.insert(0, theirs);
        hear_catalog(&mut model, &Origin::Local, providers);
        answer_new_session_agent(
            &mut model,
            Some(NewSessionAgent::Agent(selection("claude", "opus"))),
        );
        assert_eq!(
            model.landing_agent_selection(),
            Some(selection("claude", "opus"))
        );
        assert_eq!(created(&mut model), None, "that server chooses");
    }
}

#[test]
fn options_the_machines_model_lacks_are_left_out_there_alone() {
    let mut model = model();
    let fast = AgentSelection {
        options: vec![effort("high")],
        ..selection("codex", "fast")
    };
    choose(&mut model, fast.clone());
    for efforts in [&["low", "medium"][..], &[]] {
        hear_catalog(
            &mut model,
            &studio(),
            vec![listing(
                "codex",
                ProviderCatalogStatus::Fresh,
                vec![descriptor("codex", "fast", true, efforts)],
            )],
        );
        act(&mut model, ReaderAct::MoveLanding(studio()));
        assert_eq!(
            model.landing_agent_selection(),
            Some(selection("codex", "fast"))
        );
        act(&mut model, ReaderAct::MoveLanding(Origin::Local));
        assert_eq!(model.landing_agent_selection(), Some(fast.clone()));
    }
}

#[test]
fn nothing_is_said_of_the_agent_until_the_machines_models_are_known() {
    let mut model = model();
    choose(&mut model, selection("codex", "fast"));
    act(&mut model, ReaderAct::MoveLanding(studio()));
    assert_eq!(model.agent_in_view(), AgentInView::NotKnown);

    hear_catalog(
        &mut model,
        &studio(),
        vec![listing(
            "codex",
            ProviderCatalogStatus::Refreshing,
            Vec::new(),
        )],
    );
    assert_eq!(model.agent_in_view(), AgentInView::NotKnown);
    let reading = model.composer_agent_reading();
    assert!(reading.selection_parts.is_empty(), "{reading:?}");
    assert_eq!(reading.posture_words, None);

    hear_catalog(&mut model, &studio(), Vec::new());
    assert_eq!(model.agent_in_view(), AgentInView::NotKnown);
    answer_new_session_agent(&mut model, Some(NewSessionAgent::NoAgent));
    assert_eq!(model.agent_in_view(), AgentInView::Unavailable);
}

#[test]
fn a_posture_chosen_for_a_provider_the_machine_turns_out_not_to_host_is_let_go_of() {
    let mut model = model();
    choose(&mut model, selection("claude", "opus"));
    model.set_landing_approval_posture(Some(ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::AcceptEdits,
    }));
    hear_catalog(
        &mut model,
        &Origin::Local,
        vec![listing(
            "codex",
            ProviderCatalogStatus::Fresh,
            vec![descriptor("codex", "fast", true, &[])],
        )],
    );
    assert!(matches!(send(&mut model), ClientTransition::Continue));
    assert_eq!(model.composer_line(), Some(LOADING));
    answer_new_session_agent(
        &mut model,
        Some(NewSessionAgent::Agent(selection("codex", "fast"))),
    );
    assert_eq!(model.landing_approval_posture(), None);
}

#[test]
fn changing_the_model_of_an_open_session_leaves_the_landings_alone() {
    let mut model = open_on(&snapshot());
    remembered(&mut model, selection("codex", "fast"));

    let asked = choose(&mut model, selection("codex", "deep"));

    assert!(
        matches!(asked, ClientTransition::UpdateAgentSelection { .. }),
        "{asked:?}"
    );
    open_landing(&mut model);
    assert_eq!(
        model.landing_agent_selection(),
        Some(selection("codex", "fast"))
    );
}

#[test]
fn a_machine_offering_the_model_remembered_is_asked_for_it() {
    let mut model = model();
    let fast = selection("codex", "fast");
    choose(&mut model, fast.clone());
    hear_offered(&mut model, &studio(), &fast);
    to_studio(&mut model);
    assert_eq!(model.agent_in_view(), AgentInView::Selected(fast.clone()));
    assert_eq!(created(&mut model), Some(fast));
}

#[test]
fn what_a_server_gives_is_read_as_the_landing_comes_and_as_its_catalog_changes() {
    let mut model = model();
    own_lifecycle(&mut model, ManagedEvent::LandingMemory(Box::default()));
    to_studio(&mut model);
    let request = model.new_session_agent_wanted().expect("as it comes there");
    assert_eq!(request.origin(), &studio());
    let opus = selection("claude", "opus");
    hear_catalog(&mut model, &studio(), claude_only());
    apply(
        &mut model,
        ClientEvent::NewSessionAgentRead {
            request,
            said: Some(NewSessionAgent::NoAgent),
        },
    );
    assert_eq!(
        model.agent_in_view(),
        AgentInView::NotKnown,
        "it was asked before the catalog changed"
    );
    answer_new_session_agent(&mut model, Some(NewSessionAgent::Agent(opus.clone())));
    assert_eq!(model.agent_in_view(), AgentInView::Selected(opus.clone()));

    // Turned off: what it said is claimed no longer, and it is asked again.
    let off = listing("claude", ProviderCatalogStatus::Disabled, Vec::new());
    hear_catalog(&mut model, &studio(), vec![off]);
    assert_eq!(model.agent_in_view(), AgentInView::NotKnown);
    answer_new_session_agent(&mut model, Some(NewSessionAgent::NoAgent));
    assert_eq!(model.agent_in_view(), AgentInView::Unavailable);

    act(&mut model, ReaderAct::MoveLanding(Origin::Local));
    act(&mut model, ReaderAct::MoveLanding(studio()));
    assert!(model.new_session_agent_wanted().is_some(), "at each coming");
}

#[test]
fn a_late_answer_for_a_machine_the_landing_has_left_changes_nothing() {
    let mut model = model();
    own_lifecycle(&mut model, ManagedEvent::LandingMemory(Box::default()));
    to_studio(&mut model);
    let request = model.new_session_agent_wanted().expect("as it comes there");
    act(&mut model, ReaderAct::MoveLanding(Origin::Local));
    let before = model.agent_in_view();
    let said = Some(NewSessionAgent::Agent(selection("claude", "opus")));
    apply(
        &mut model,
        ClientEvent::NewSessionAgentRead { request, said },
    );
    assert_eq!(model.agent_in_view(), before);
    act(&mut model, ReaderAct::MoveLanding(studio()));
    assert_eq!(model.agent_in_view(), AgentInView::NotKnown);
}

#[test]
fn a_server_whose_default_cannot_be_read_has_nothing_claimed_of_it() {
    let mut model = model();
    own_lifecycle(&mut model, ManagedEvent::LandingMemory(Box::default()));
    to_studio(&mut model);
    answer_new_session_agent(&mut model, None);
    assert_eq!(model.agent_in_view(), AgentInView::NotKnown);
    assert_eq!(model.worktree_provider(), None);
    assert_eq!(model.landing_posture_provider(), None);
    assert_eq!(created(&mut model), None, "a session may still be begun");
}

#[test]
fn a_prompt_waits_while_it_is_not_known_whether_the_model_is_offered() {
    let mut model = model();
    let fast = selection("codex", "fast");
    choose(&mut model, fast.clone());
    to_studio(&mut model);
    assert!(matches!(send(&mut model), ClientTransition::Continue));
    assert_eq!(model.composer_line(), Some(LOADING));
    assert!(model.provisional().is_none());

    let failed = ProviderCatalogStatus::Failed {
        message: "codex is not signed in".to_owned(),
    };
    hear_catalog(
        &mut model,
        &studio(),
        vec![listing("codex", failed, Vec::new())],
    );
    assert_eq!(
        model.composer_line(),
        Some(
            "Could not load the models here: codex is not signed in; choose another to start a session"
        )
    );

    hear_offered(&mut model, &studio(), &fast);
    assert_eq!(model.composer_line(), None, "it waits no longer");
    assert_eq!(created(&mut model), Some(fast));
}

#[test]
fn a_prompt_here_goes_at_once_with_the_agent_remembered_whatever_is_known_of_it() {
    let fast = selection("codex", "fast");
    for status in [
        None,
        Some(ProviderCatalogStatus::Refreshing),
        Some(ProviderCatalogStatus::Failed {
            message: "codex is not signed in".to_owned(),
        }),
    ] {
        let mut model = model();
        remembered(&mut model, fast.clone());
        if let Some(status) = status {
            let codex = listing("codex", status, Vec::new());
            hear_catalog(&mut model, &Origin::Local, vec![codex]);
        }
        assert_eq!(model.agent_in_view(), AgentInView::NotKnown, "no claim yet");
        assert_eq!(created(&mut model), Some(fast.clone()));
    }

    let mut nothing_chosen = model();
    own_lifecycle(
        &mut nothing_chosen,
        ManagedEvent::LandingMemory(Box::default()),
    );
    assert_eq!(created(&mut nothing_chosen), None, "the server chooses");
}

#[test]
fn a_worktree_and_a_posture_here_are_of_the_agent_remembered_before_the_catalog_is_known() {
    let posture = ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::AcceptEdits,
    };
    let mut model = model();
    // Nothing remembered and no word from the Server: there is none to name.
    let mut unnamed = model.clone();
    own_lifecycle(&mut unnamed, ManagedEvent::LandingMemory(Box::default()));
    let mut postured = unnamed.clone();
    postured.set_landing_approval_posture(Some(posture.clone()));
    unnamed.landing_mut().set_new_worktree(Some(intent()));
    for mut waiting in [unnamed, postured] {
        assert!(matches!(send(&mut waiting), ClientTransition::Continue));
        assert_eq!(waiting.composer_line(), Some(LOADING));
    }

    let opus = selection("claude", "opus");
    remembered(&mut model, opus.clone());
    model.set_landing_approval_posture(Some(posture.clone()));
    let ClientTransition::CreateSession { request, .. } = send(&mut model.clone()) else {
        panic!("expected a session to be asked for");
    };
    assert_eq!(request.agent_selection, Some(opus));
    assert_eq!(request.approval_posture, Some(posture));

    model.adopt_landing(ResolvedWorkspace::directory(root().to_path_buf()));
    model.landing_mut().set_new_worktree(Some(intent()));
    write(&mut model, "mend the gate");
    let landing = model.landing_place();
    let delivery = PromptDelivery::Steer;
    let asked = act(&mut model, ReaderAct::Submit { delivery, landing }).transition;
    let ClientTransition::PrepareCheckout { request, .. } = asked else {
        panic!("expected a worktree to be asked for, got {asked:?}");
    };
    assert_eq!(request.provider, ProviderId::new("claude"));
}

#[test]
fn a_prompt_held_on_a_remote_is_left_to_the_reader_to_send() {
    let mut model = model();
    let fast = selection("codex", "fast");
    remembered(&mut model, fast.clone());
    to_studio(&mut model);
    assert!(matches!(send(&mut model), ClientTransition::Continue));
    assert_eq!(model.composer_line(), Some(LOADING));

    let heard = ManagedEvent::ModelCatalog(shaman_protocol::ModelCatalog {
        providers: vec![listing(
            "codex",
            ProviderCatalogStatus::Fresh,
            vec![descriptor("codex", "fast", true, &[])],
        )],
    });
    let applied = catalog(&mut model, &studio(), heard);
    assert!(matches!(applied.transition, ClientTransition::Continue));
    assert_eq!(model.composer_line(), None);
    assert!(model.provisional().is_none());
    assert!(!model.drafts().text(&model.draft_in_view()).is_empty());
}

#[test]
fn a_catalog_that_cannot_be_read_is_said_rather_than_waited_on() {
    let mut model = model();
    choose(&mut model, selection("codex", "fast"));
    to_studio(&mut model);
    model
        .model_picker_mut()
        .note_unread(studio(), "timed out".to_owned());
    assert!(matches!(send(&mut model), ClientTransition::Continue));
    assert_eq!(
        model.composer_line(),
        Some("Could not load the models here: timed out; choose another to start a session")
    );
}

#[test]
fn an_agent_mode_past_a_remotes_ceiling_is_left_out_there_alone() {
    let planning = AgentSelection {
        options: vec![ModelOptionSelection {
            id: ModelOptionId::new("plan"),
            value: ModelOptionValue::Toggle { enabled: true },
        }],
        ..selection("gemini", "pro")
    };
    let pro = ModelDescriptor {
        options: vec![ModelOptionDescriptor {
            id: ModelOptionId::new("plan"),
            label: "Plan".to_owned(),
            description: None,
            role: ModelOptionRole::Mode,
            kind: ModelOptionKind::Toggle { default: false },
        }],
        ..model_of("gemini", "pro")
    };
    let mut model = model();
    choose(&mut model, planning.clone());
    let mut remote = paired("studio", "studio-fp");
    remote.capabilities = Some(PeerGrantPreset::Operate.capabilities().to_vec());
    remote.posture_ceiling = Some(PostureCeiling::Routine);
    own_lifecycle(&mut model, ManagedEvent::Remotes(vec![remote]));
    for origin in [Origin::Local, studio()] {
        let fresh = ProviderCatalogStatus::Fresh;
        let offered = vec![listing("gemini", fresh, vec![pro.clone()])];
        hear_catalog(&mut model, &origin, offered);
    }

    act(&mut model, ReaderAct::MoveLanding(studio()));
    assert_eq!(created(&mut model), Some(selection("gemini", "pro")));
    act(&mut model, ReaderAct::MoveLanding(Origin::Local));
    assert_eq!(created(&mut model), Some(planning));
}
