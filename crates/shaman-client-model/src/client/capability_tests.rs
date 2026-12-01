//! What the model offers of a Session's Provider follows what that
//! Provider's Origin's catalog declares it can do (ADR-0091): steering,
//! moving, stopping a Subagent alone, taking images, and the glyph naming it,
//! with the Native Providers' own declarations standing in where a catalog
//! from an older Server names none.

use shaman_protocol::{
    AgentSelection, AttachmentId, ModelId, Outlook, PromptDelivery, PromptStatus,
    ProviderCapabilities, ProviderId, ProviderKind, TurnStatus,
};

use super::{CANNOT_MOVE, ClientModel, CommandAvailability};
use crate::{
    client::AvailabilityContext,
    commands::SemanticCommandId,
    draft::DraftKey,
    entrance::{ClientEvent, ClientTransition, ReaderAct},
    fixtures::{
        acp, act, apply, hear_catalog, holding, land, listed, model, on_provider, open_on,
        snapshot, submit, turn, write,
    },
    keys::{ComposerAct, ComposerButton},
};

/// What an ACP Provider that steers, moves and takes images declares, but
/// for whatever `change` turns off.
fn declaring(change: impl FnOnce(&mut ProviderCapabilities)) -> ProviderCapabilities {
    let mut capabilities = ProviderCapabilities::default();
    change(&mut capabilities);
    capabilities
}

/// The local Server's catalog lists Codex as a Native Provider and Gemini
/// as an ACP Provider declaring `gemini`.
fn hear_local(model: &mut ClientModel, gemini: ProviderCapabilities) {
    hear_catalog(
        model,
        &Outlook::Local,
        vec![
            listed(
                "codex",
                "Codex",
                Some(ProviderKind::Native),
                Some(crate::providers::floor_capabilities(&ProviderId::new(
                    "codex",
                ))),
            ),
            acp("gemini", "Gemini", gemini),
        ],
    );
}

/// A model with a Session open on `provider`, a Turn at work in it.
fn working_on(provider: &str, gemini: ProviderCapabilities) -> ClientModel {
    let mut session = on_provider(snapshot(), provider);
    session.turns = vec![turn(None, TurnStatus::Active)];
    let mut model = open_on(&session);
    hear_local(&mut model, gemini);
    model
}

fn admitted_delivery(model: &mut ClientModel) -> PromptDelivery {
    match submit(model, PromptDelivery::Steer).transition {
        ClientTransition::AdmitPrompt { request, .. } => request.delivery,
        other => panic!("expected an admission, got {other:?}"),
    }
}

#[test]
fn a_prompt_to_a_working_turn_of_a_provider_taking_no_steer_queues_instead() {
    let mut model = working_on("gemini", declaring(|c| c.supports_steer = false));
    write(&mut model, "and also");
    assert_eq!(
        model.composer_button(false),
        ComposerButton {
            act: ComposerAct::Queue,
            enabled: true
        }
    );
    assert_eq!(admitted_delivery(&mut model), PromptDelivery::Queue);

    // A Provider that steers, Native or not, is steered as ever.
    for provider in ["gemini", "codex"] {
        let mut model = working_on(provider, ProviderCapabilities::default());
        write(&mut model, "and also");
        assert_eq!(model.composer_button(false).act, ComposerAct::Steer);
        assert_eq!(admitted_delivery(&mut model), PromptDelivery::Steer);
    }
}

#[test]
fn a_queued_prompt_of_a_provider_taking_no_steer_is_never_promoted_to_one() {
    let mut session = on_provider(snapshot(), "gemini");
    session.turns = vec![turn(None, TurnStatus::Active)];
    let mut model = open_on(&session);
    hear_local(&mut model, declaring(|c| c.supports_steer = false));
    write(&mut model, "later");
    let prompt = match submit(&mut model, PromptDelivery::Queue).transition {
        ClientTransition::AdmitPrompt { request, .. } => request.prompt,
        other => panic!("expected an admission, got {other:?}"),
    };
    land(
        &mut model,
        &holding(
            &session,
            &prompt,
            PromptDelivery::Queue,
            PromptStatus::Pending,
        ),
    );

    let queued = model.queued_prompts(session.session.id);
    assert_eq!(queued.len(), 1);
    assert!(queued[0].admitted && !queued[0].steerable());

    let applied = act(&mut model, ReaderAct::PromoteQueuedPrompt(prompt.id));
    assert_eq!(applied.transition, ClientTransition::Continue);
    assert_eq!(
        model.composer_line(),
        Some("Gemini takes no steer, so queued prompts wait for the turn to end")
    );
}

#[test]
fn move_is_unavailable_on_a_session_whose_provider_cannot_move_one() {
    let ctx = AvailabilityContext::for_tui();
    let mut fixed = open_on(&on_provider(snapshot(), "gemini"));
    hear_local(&mut fixed, declaring(|c| c.supports_move = false));
    assert_eq!(
        fixed.command_availability(SemanticCommandId::SessionMove, &ctx),
        CommandAvailability::Unavailable(CANNOT_MOVE.to_owned())
    );

    let mut moving = open_on(&on_provider(snapshot(), "gemini"));
    hear_local(&mut moving, ProviderCapabilities::default());
    assert_eq!(
        moving.command_availability(SemanticCommandId::SessionMove, &ctx),
        CommandAvailability::Available
    );
}

/// `/context` stays offered whatever a Provider declares of its context: a
/// Provider that cannot say answers the Server's unsupported fallback, as
/// Codex always has.
#[test]
fn context_is_offered_whether_or_not_the_provider_breaks_its_context_down() {
    let mut model = open_on(&on_provider(snapshot(), "gemini"));
    hear_local(
        &mut model,
        declaring(|c| c.offers_context_breakdown = false),
    );
    assert_eq!(
        model.command_availability(
            SemanticCommandId::SessionContext,
            &AvailabilityContext::for_tui()
        ),
        CommandAvailability::Available
    );
}

fn choose(model: &mut ClientModel, provider: &str) {
    act(
        model,
        ReaderAct::ChooseAgentSelection(AgentSelection {
            provider: ProviderId::new(provider),
            model: ModelId::new("model"),
            options: Vec::new(),
        }),
    );
}

#[test]
fn an_image_is_refused_before_it_is_attached_for_a_provider_taking_none() {
    let mut model = model();
    hear_local(
        &mut model,
        declaring(|c| c.supports_image_attachments = false),
    );
    choose(&mut model, "codex");
    assert_eq!(model.image_attachment_refusal(), None);
    choose(&mut model, "gemini");
    assert_eq!(
        model.image_attachment_refusal().as_deref(),
        Some("Gemini takes no images, so this one can't be attached")
    );
}

#[test]
fn a_landing_turned_to_a_provider_taking_no_images_keeps_its_image_and_will_not_send_it() {
    let mut model = model();
    hear_local(
        &mut model,
        declaring(|c| c.supports_image_attachments = false),
    );
    choose(&mut model, "codex");
    write(&mut model, "Look at this");
    model
        .drafts_mut()
        .draft_mut(DraftKey::Landing)
        .insert_attachment(0..0, AttachmentId::new("picture"))
        .expect("the start is a span");

    choose(&mut model, "gemini");
    let warning = "Gemini takes no images; remove the image or switch provider";
    let notice = |model: &ClientModel| model.composer_notice().map(|notice| notice.into_owned());
    assert_eq!(notice(&model).as_deref(), Some(warning));
    // Something said over it goes, and the warning stands again.
    model.say("Something else");
    assert_eq!(notice(&model).as_deref(), Some("Something else"));
    let refused = submit(&mut model, PromptDelivery::Steer);
    assert_eq!(refused.transition, ClientTransition::Continue);
    assert_eq!(notice(&model).as_deref(), Some(warning));
    assert_eq!(
        model
            .drafts()
            .get(&DraftKey::Landing)
            .map(|draft| draft.bindings().attachments().count()),
        Some(1),
        "the image stays in the draft"
    );

    // Removing the image takes the warning with it.
    let mut removed = model.clone();
    removed
        .drafts_mut()
        .draft_mut(DraftKey::Landing)
        .demote_attachments(|_| true);
    assert_eq!(notice(&removed), None);

    // Turning back takes the warning away, and the draft sends.
    choose(&mut model, "codex");
    assert_eq!(notice(&model), None);
    assert!(matches!(
        submit(&mut model, PromptDelivery::Steer).transition,
        ClientTransition::CreateSession { .. }
    ));
}

/// While the Session a route names is on its way, its draft goes to a
/// Provider not yet known: none is named for it, least of all the Landing's.
#[test]
fn a_session_still_loading_takes_its_draft_for_no_providers_but_its_own() {
    let mut model = model();
    hear_local(
        &mut model,
        declaring(|c| c.supports_image_attachments = false),
    );
    choose(&mut model, "gemini");
    assert!(model.image_attachment_refusal().is_some());

    let session = on_provider(snapshot(), "codex");
    let target = model.in_outlook(session.session.id);
    act(
        &mut model,
        ReaderAct::OpenSession(target, crate::fixtures::moment()),
    );
    assert!(model.open().is_loading());
    assert_eq!(model.image_attachment_refusal(), None);
    assert_eq!(model.capabilities_in_view(), None);

    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session.clone()),
            moment: crate::fixtures::moment(),
        },
    );
    assert!(!model.open().is_loading());
    assert_eq!(model.image_attachment_refusal(), None);
    assert!(model.capabilities_in_view().is_some());
}

#[test]
fn a_paired_remotes_acp_provider_is_named_by_the_plug_as_a_local_one_is() {
    let mut model = model();
    let studio = Outlook::Remote("studio".to_owned());
    hear_catalog(
        &mut model,
        &studio,
        vec![acp("gemini", "Gemini", ProviderCapabilities::default())],
    );
    let gemini = ProviderId::new("gemini");
    let picker = model.model_picker();
    assert_eq!(
        picker.glyph_on(&studio, &gemini),
        Some(shaman_icons::ACP_PROVIDER)
    );
    assert_eq!(picker.display_name_on(&studio, &gemini), "Gemini");
    // Nothing this machine's own Server lists says what it is here.
    assert_eq!(picker.glyph_on(&Outlook::Local, &gemini), None);
    assert_eq!(picker.display_name_on(&Outlook::Local, &gemini), "gemini");

    hear_local(&mut model, ProviderCapabilities::default());
    choose(&mut model, "gemini");
    assert_eq!(
        model.composer_agent_reading().provider_glyph,
        Some(shaman_icons::ACP_PROVIDER)
    );
}

/// A catalog from a Server older than ACP Providers names no capabilities,
/// and its Native Providers keep what they declared then.
#[test]
fn a_native_provider_without_declared_capabilities_falls_back_on_the_floor() {
    let mut model = model();
    hear_catalog(
        &mut model,
        &Outlook::Local,
        vec![listed("claude", "Claude", None, None)],
    );
    let picker = model.model_picker();
    let claude = ProviderId::new("claude");
    let floor = crate::providers::floor_capabilities(&claude);
    assert_eq!(picker.capabilities_on(&Outlook::Local, &claude), floor);
    assert!(floor.supports_subagent_stop);
    assert_eq!(
        picker.glyph_on(&Outlook::Local, &claude),
        shaman_icons::provider_glyph("claude")
    );
}
