//! Which Agent the Landing begins with, on whichever machine it stands: the
//! one last chosen, where that machine offers it, and its own default where
//! it does not.

use shaman_protocol::{
    AgentSelection, ApprovalPosture, ClaudePermissionMode, LandingChoice, LandingMemory,
    ModelAvailability, ModelDescriptor, ModelId, ModelOptionChoice, ModelOptionChoiceId,
    ModelOptionDescriptor, ModelOptionId, ModelOptionKind, ModelOptionRole, ModelOptionSelection,
    ModelOptionValue, Origin, ProviderCatalogStatus, ProviderId, ProviderModelCatalog, SessionId,
};

use super::{AgentInView, ClientModel};
use crate::{
    entrance::{ClientEvent, ClientTransition, ReaderAct},
    events::ManagedEvent,
    fixtures::{
        act, apply, catalog, health, hear_catalog, listed, model, model_of, open_landing, open_on,
        own_lifecycle, snapshot, studio,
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
        model.landing_agent_selection(),
        Some(AgentSelection {
            options: vec![effort("low")],
            ..selection("claude", "opus")
        }),
        "its catalog says its default where its health has not"
    );

    let mut answered = health(SessionId::new());
    answered.new_session_agent_selection = Some(selection("claude", "sonnet"));
    catalog(&mut model, &studio(), ManagedEvent::Connected(answered));
    assert_eq!(
        model.landing_agent_selection(),
        Some(selection("claude", "sonnet"))
    );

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
        assert_eq!(
            model.landing_agent_selection().map(|chosen| chosen.model),
            Some(ModelId::new("opus"))
        );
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
