//! The model through its one entrance, headless: no Server and no runtime,
//! only events and reader acts in and transitions and readings out. A reader
//! begins a Provisional Session from the Landing, sends a Prompt, steers the
//! Turn it began, queues another and promotes it, and interrupts; and what a
//! Server says ends, replaces or moves the Session under them.

use std::time::Duration;

use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, CommandAutoExpand, CompactSessionRequest,
    EffectiveSettings, MoveDestination, Outlook, PromptDelivery, PromptStatus,
    SessionCatalogRevision, SessionCatalogSnapshot, SessionDeleted, SessionId, SessionReference,
    SessionSnapshot, SettingsSnapshot, TranscriptItem, TurnStatus, WorkspacePaths,
};

use super::*;
use crate::{
    commands::SemanticCommandId,
    draft::DraftKey,
    events::ManagedEvent,
    fixtures::kept_going_by_a_subagent,
    fixtures::{
        act, apply, command, health, holding, land, model, moment, moment_at, open_on, root,
        snapshot, submit, turn, write,
    },
    keys::ComposerMode,
    transcript::FoldStep,
    view::{FoldDisclosure, PressedUnit, UnitPress},
};

fn admitted(applied: &Applied) -> (SessionReference, AdmitPromptRequest) {
    match &applied.transition {
        ClientTransition::AdmitPrompt { session, request } => (session.clone(), request.clone()),
        other => panic!("expected an admission, got {other:?}"),
    }
}

fn lifecycle(model: &mut ClientModel, event: ManagedEvent) -> Applied {
    apply(
        model,
        ClientEvent::Lifecycle {
            event: Box::new(event),
            moment: moment(),
        },
    )
}

#[test]
fn a_reader_begins_a_session_sends_steers_queues_and_interrupts() {
    let mut model = model();

    // The Landing's first Prompt claims a Provisional Session and asks for it.
    write(&mut model, "Fix the bug");
    let applied = submit(&mut model, PromptDelivery::Steer);
    assert_eq!(
        applied.submitted,
        Some(SubmissionOutcome::Claimed { retried: false })
    );
    let ClientTransition::CreateSession(creation) = applied.transition else {
        panic!("the claim asks for its Session");
    };
    let first = creation.prompt;
    assert_eq!(
        model.provisional().map(|claim| claim.prompt().id),
        Some(first.id)
    );

    // The Server answers with the Session it made, Working on that Prompt,
    // which stands in the claim's place.
    let mut made = holding(
        &snapshot(),
        &first,
        PromptDelivery::Steer,
        PromptStatus::Delivered,
    );
    made.turns = vec![turn(Some(first.id), TurnStatus::Active)];
    let applied = apply(
        &mut model,
        ClientEvent::SessionCreated {
            snapshot: Box::new(made.clone()),
            moment: moment(),
        },
    );
    assert!(applied.released.is_some(), "the claim is let go of");
    assert_eq!(applied.transition, ClientTransition::Continue);
    let session = model.in_outlook(made.session.id);
    assert!(model.provisional().is_none());
    assert_eq!(model.open().reference(), Some(&session));
    assert_eq!(model.draft_in_view(), DraftKey::Session(session.clone()));

    // A Prompt sent while the Turn works steers it, and is drawn from this
    // Client's hand until the Session reports it.
    write(&mut model, "Look at the tests too");
    let applied = submit(&mut model, PromptDelivery::Steer);
    assert_eq!(applied.submitted, Some(SubmissionOutcome::Admitted));
    let (asked, steer) = admitted(&applied);
    assert_eq!(asked, session);
    assert_eq!(steer.delivery, PromptDelivery::Steer);
    apply(
        &mut model,
        ClientEvent::PromptAdmitted {
            session: session.clone(),
            prompt_id: steer.prompt.id,
        },
    );
    let steering = holding(
        &made,
        &steer.prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    land(&mut model, &steering);
    assert!(model.drafts().is_empty(&DraftKey::Session(session.clone())));
    assert!(
        model
            .pending_prompts(made.session.id)
            .iter()
            .any(|pending| pending.prompt.id == steer.prompt.id)
    );

    // A Prompt queued waits to begin a Turn of its own, and the reader takes
    // the queue to promote it to a steer of the working Turn.
    write(&mut model, "Then update the changelog");
    let (_, queued) = admitted(&submit(&mut model, PromptDelivery::Queue));
    assert_eq!(queued.delivery, PromptDelivery::Queue);
    land(
        &mut model,
        &holding(
            &steering,
            &queued.prompt,
            PromptDelivery::Queue,
            PromptStatus::Pending,
        ),
    );
    act(&mut model, ReaderAct::OpenQueuedPrompts);
    assert_eq!(
        act(&mut model, ReaderAct::PromoteSelectedPrompt).transition,
        ClientTransition::PromotePrompt {
            session: session.clone(),
            prompt_id: queued.prompt.id
        }
    );

    // The interrupt asks for a second press, then stops the working Turn.
    act(&mut model, ReaderAct::RequestInterrupt(moment()));
    assert!(matches!(
        model.composer_mode(),
        ComposerMode::InterruptConfirmation {
            turn_id: Some(_),
            ..
        }
    ));
    assert_eq!(
        act(&mut model, ReaderAct::ConfirmInterrupt(moment())).transition,
        ClientTransition::InterruptSession { session }
    );
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn an_interrupt_confirmed_while_the_session_is_claimed_is_sent_once_it_arrives() {
    let mut model = model();
    write(&mut model, "Begin");
    let ClientTransition::CreateSession(creation) =
        submit(&mut model, PromptDelivery::Steer).transition
    else {
        panic!("the claim asks for its Session");
    };
    act(&mut model, ReaderAct::RequestInterrupt(moment()));
    assert_eq!(
        act(&mut model, ReaderAct::ConfirmInterrupt(moment())).transition,
        ClientTransition::Continue,
        "nothing to send it to yet"
    );

    let mut made = snapshot();
    made.session.working_since = Some(shaman_protocol::SessionTimestamp(1));
    let made = holding(
        &made,
        &creation.prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    let applied = apply(
        &mut model,
        ClientEvent::SessionCreated {
            snapshot: Box::new(made.clone()),
            moment: moment(),
        },
    );
    let session = model.in_outlook(made.session.id);
    assert_eq!(
        applied.transition,
        ClientTransition::InterruptSession {
            session: session.clone()
        }
    );

    // The Prompt the interrupt withdraws comes back to the draft.
    let mut withdrawn = made.clone();
    withdrawn.revision = shaman_protocol::SessionRevision(made.revision.0 + 1);
    withdrawn.prompts[0].status = PromptStatus::Cancelled;
    land(&mut model, &withdrawn);
    assert_eq!(model.drafts().text(&DraftKey::Session(session)), "Begin");
}

#[test]
fn a_root_session_whose_turn_settles_while_open_is_reported_viewed() {
    let mut session = snapshot();
    let working = turn(None, TurnStatus::Active);
    session.turns = vec![working.clone()];
    let mut model = open_on(&session);

    // An update that settles nothing asks nothing.
    let unsettled = crate::fixtures::update(
        &mut model,
        &session,
        vec![shaman_protocol::SessionChange::SessionStatusChanged {
            status: shaman_protocol::SessionStatus::Active,
        }],
    );
    assert_eq!(unsettled.transition, ClientTransition::Continue);

    let mut at = session.clone();
    at.revision = shaman_protocol::SessionRevision(session.revision.0 + 1);
    let settled = crate::fixtures::update(
        &mut model,
        &at,
        vec![shaman_protocol::SessionChange::TurnStatusChanged {
            turn_id: working.id,
            status: TurnStatus::Completed,
            settled_at: Some(shaman_protocol::SessionTimestamp(2_000)),
        }],
    );

    assert_eq!(
        settled.transition,
        ClientTransition::ViewSession(model.in_outlook(session.session.id))
    );
}

#[test]
fn a_replaced_server_keeps_the_reader_in_the_open_session_with_its_draft() {
    let mut session = snapshot();
    let working = turn(None, TurnStatus::Active);
    session.turns = vec![working.clone()];
    session.session.working_since = Some(shaman_protocol::SessionTimestamp(1_000));
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
    );
    write(&mut model, "half written");
    act(
        &mut model,
        ReaderAct::ChooseAgentSelection(shaman_protocol::AgentSelection {
            provider: shaman_protocol::ProviderId::new("codex"),
            model: shaman_protocol::ModelId::new("fast"),
            options: Vec::new(),
        }),
    );

    let applied = lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
    );

    assert_eq!(
        applied.lifecycle,
        Some(Lifecycle::Connected { replaced: true })
    );
    assert!(applied.restarted, "a restart this Client did not ask for");
    assert_eq!(applied.ended, None);
    assert_eq!(applied.transition, ClientTransition::Continue);
    assert_eq!(model.open().route(), Some(&reference));
    assert!(model.view(&reference).is_some());
    assert!(
        !model.selection_update_pending(),
        "what was asked of the old Server is the new one's reading to say"
    );
    assert_eq!(
        model.drafts().text(&DraftKey::Session(reference)),
        "half written"
    );
    assert!(model.drafts().is_empty(&DraftKey::Landing));
    assert_eq!(
        model.composer_line(),
        None,
        "the model says nothing of its own"
    );
    assert!(
        !applied.landing_selection_taken,
        "the Landing is not in view"
    );

    // The new Server reads the Session afresh as it settled it: the Turn the
    // stop left open failed, saying why, which the Transcript's own rows say.
    let mut restored = session.clone();
    restored.revision = shaman_protocol::SessionRevision(session.revision.0 + 1);
    restored.session.working_since = None;
    restored.turns[0].status = TurnStatus::Failed;
    let error = ActivityId::new();
    restored.activities.push(Activity::Error {
        id: error,
        turn_id: working.id,
        text: "The server stopped before this Turn finished.".to_owned(),
    });
    restored
        .transcript
        .push(TranscriptItem::Activity { activity_id: error });
    land(&mut model, &restored);

    let rows = model.transcript_rows().expect("the Session is read").len();
    let said = (0..rows)
        .filter_map(|index| {
            model.read_transcript_unit(index, |unit| match unit {
                crate::transcript::TranscriptUnit::Activity(Activity::Error { text, .. }) => {
                    Some(text.clone())
                }
                _ => None,
            })
        })
        .flatten()
        .collect::<Vec<_>>();
    assert_eq!(said, ["The server stopped before this Turn finished."]);
    assert_eq!(model.composer_line(), None);
    assert_eq!(
        model
            .drafts()
            .text(&DraftKey::Session(model.in_outlook(session.session.id))),
        "half written"
    );
}

#[test]
fn a_new_instance_this_client_asked_for_raises_no_notice_and_the_next_unasked_one_does() {
    let mut model = model();
    lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
    );

    model.note_new_instance_asked();
    let asked = lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
    );
    assert_eq!(
        asked.lifecycle,
        Some(Lifecycle::Connected { replaced: true })
    );
    assert!(!asked.restarted, "this Client asked for it");

    let unasked = lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
    );
    assert!(
        unasked.restarted,
        "the ask was answered by the instance before"
    );
}

#[test]
fn an_ask_answered_by_the_same_instance_is_spent_all_the_same() {
    let mut model = model();
    let instance = SessionId::new();
    lifecycle(&mut model, ManagedEvent::Connected(health(instance)));
    lifecycle(
        &mut model,
        ManagedEvent::Recovering(crate::fixtures::recovering(1)),
    );

    model.note_new_instance_asked();
    let same = lifecycle(&mut model, ManagedEvent::Connected(health(instance)));
    assert!(
        !same.restarted,
        "the same instance answering again restarted nothing"
    );

    let unasked = lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
    );
    assert!(unasked.restarted);
}

#[test]
fn a_first_answer_raises_no_notice() {
    let mut model = model();

    let applied = lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
    );

    assert!(!applied.restarted);
}

/// The reader submits from the Landing with a new Worktree intended: a
/// preparation is asked, and answers the request asked and its attempt.
fn preparing(
    model: &mut ClientModel,
) -> (
    crate::submission::PreparationAttempt,
    PromptId,
    shaman_protocol::PrepareCheckoutRequest,
) {
    write(model, "Begin");
    let applied = act(
        model,
        ReaderAct::Submit {
            delivery: PromptDelivery::Steer,
            landing: crate::submission::LandingPlace {
                new_worktree: Some(crate::fixtures::intent()),
                ..crate::fixtures::landing()
            },
        },
    );
    match applied.transition {
        ClientTransition::PrepareCheckout {
            attempt,
            prompt_id,
            request,
        } => (attempt, prompt_id, request),
        other => panic!("expected a preparation, got {other:?}"),
    }
}

#[test]
fn a_worktree_preparation_in_progress_is_asked_again_of_a_replaced_server() {
    let mut model = model();
    lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
    );
    let (first, prompt_id, request) = preparing(&mut model);

    let applied = lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
    );

    let ClientTransition::PrepareCheckout {
        attempt,
        prompt_id: asked_for,
        request: asked,
    } = applied.transition
    else {
        panic!(
            "the preparation is asked again, got {:?}",
            applied.transition
        );
    };
    assert_ne!(attempt, first, "as an attempt of its own");
    assert_eq!(asked_for, prompt_id);
    assert_eq!(
        asked, request,
        "the same request, naming the same preparation"
    );
    assert!(applied.released.is_none());
    assert!(model.provisional().is_some(), "the claim stands, preparing");
    assert!(
        model.drafts().is_empty(&DraftKey::Landing),
        "nothing is given back"
    );
    assert_eq!(model.composer_line(), None);

    // The first attempt's failure, as its connection went, answers nothing.
    let late = apply(
        &mut model,
        ClientEvent::CheckoutPreparationFailed {
            attempt: first,
            prompt_id,
            error: "connection reset".to_owned(),
        },
    );
    assert!(!late.answered);
    assert!(model.awaits_preparation(attempt, prompt_id));
}

#[test]
fn a_preparation_that_fails_as_its_server_goes_away_is_asked_again_when_it_answers() {
    let mut model = model();
    let instance = SessionId::new();
    lifecycle(&mut model, ManagedEvent::Connected(health(instance)));
    let (first, prompt_id, request) = preparing(&mut model);

    lifecycle(
        &mut model,
        ManagedEvent::Recovering(crate::fixtures::recovering(1)),
    );
    let failed = apply(
        &mut model,
        ClientEvent::CheckoutPreparationFailed {
            attempt: first,
            prompt_id,
            error: "connection reset".to_owned(),
        },
    );
    assert!(failed.released.is_none(), "the claim is not let go of");
    assert!(model.provisional().is_some());
    assert!(model.drafts().is_empty(&DraftKey::Landing));

    let applied = lifecycle(&mut model, ManagedEvent::Connected(health(instance)));

    match applied.transition {
        ClientTransition::PrepareCheckout {
            prompt_id: asked_for,
            request: asked,
            ..
        } => {
            assert_eq!(asked_for, prompt_id);
            assert_eq!(asked, request);
        }
        other => panic!("the preparation is asked again, got {other:?}"),
    }
}

#[test]
fn a_preparation_in_progress_at_the_same_instance_answering_again_is_left_to_its_answer() {
    let mut model = model();
    let instance = SessionId::new();
    lifecycle(&mut model, ManagedEvent::Connected(health(instance)));
    let (attempt, prompt_id, _) = preparing(&mut model);
    lifecycle(
        &mut model,
        ManagedEvent::Recovering(crate::fixtures::recovering(1)),
    );

    let applied = lifecycle(&mut model, ManagedEvent::Connected(health(instance)));

    assert_eq!(applied.transition, ClientTransition::Continue);
    assert!(model.awaits_preparation(attempt, prompt_id));
}

#[test]
fn a_preparation_that_fails_while_its_server_answers_refuses_the_claim() {
    let mut model = model();
    lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
    );
    let (attempt, prompt_id, _) = preparing(&mut model);

    let failed = apply(
        &mut model,
        ClientEvent::CheckoutPreparationFailed {
            attempt,
            prompt_id,
            error: "The directory is not a Repository".to_owned(),
        },
    );

    assert!(failed.answered);
    assert!(
        model
            .provisional()
            .is_some_and(crate::submission::ProvisionalSession::refused),
        "refused as any failure is, for Return to ask again"
    );
}

#[test]
fn a_session_the_new_server_does_not_hold_sends_its_reader_to_the_landing_with_the_draft() {
    let mut session = snapshot();
    session.turns = vec![turn(None, TurnStatus::Active)];
    session.session.working_since = Some(shaman_protocol::SessionTimestamp(1_000));
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
    );
    write(&mut model, "Queued");
    let (_, queued) = admitted(&submit(&mut model, PromptDelivery::Queue));
    land(
        &mut model,
        &holding(
            &session,
            &queued.prompt,
            PromptDelivery::Queue,
            PromptStatus::Pending,
        ),
    );
    write(&mut model, "half written");

    lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
    );
    let applied = lifecycle(
        &mut model,
        ManagedEvent::SessionCatalogReconciled(SessionCatalogSnapshot {
            workspace_paths: WorkspacePaths::default(),
            revision: SessionCatalogRevision::INITIAL,
            session_ids: Vec::new(),
            checkout_states: Vec::new(),
        }),
    );

    assert_eq!(applied.ended, Some(reference.clone()));
    assert!(model.open().route().is_none());
    assert_eq!(model.drafts().text(&DraftKey::Landing), "half written");
    let landing = model.drafts_mut().draft_mut(DraftKey::Landing);
    assert!(landing.recall_previous().is_some());
    assert_eq!(
        landing.text(),
        "Queued",
        "the Prompt no Server holds comes back with it"
    );
    assert_eq!(
        model.composer_line(),
        Some("Session ended because the restarted server does not hold it")
    );
    assert!(!model.drafts().holds(&DraftKey::Session(reference)));
}

#[test]
fn a_deleted_open_session_ends_with_its_draft_and_what_was_asked_of_it() {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    write(&mut model, "Never sent");
    let (_, steer) = admitted(&submit(&mut model, PromptDelivery::Steer));
    // The Leader would stand across anything that leaves the keys alone.
    act(&mut model, ReaderAct::BeginLeader);

    let applied = lifecycle(
        &mut model,
        ManagedEvent::SessionDeleted(SessionDeleted {
            session_id: session.session.id,
        }),
    );

    assert_eq!(applied.ended, Some(reference.clone()));
    assert!(model.has_departed(&reference));
    assert!(model.open().route().is_none());
    assert!(!model.drafts().holds(&DraftKey::Session(reference)));
    assert!(model.pending_prompts(session.session.id).is_empty());
    assert!(
        model
            .pending_prompts(session.session.id)
            .iter()
            .all(|pending| pending.prompt.id != steer.prompt.id)
    );
    assert_eq!(
        model.composer_line(),
        Some("Session ended because it was deleted")
    );
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn a_reconciled_catalog_without_the_open_session_ends_it_too() {
    let session = snapshot();
    let mut model = open_on(&session);

    let applied = lifecycle(
        &mut model,
        ManagedEvent::SessionCatalogReconciled(SessionCatalogSnapshot {
            workspace_paths: WorkspacePaths::default(),
            revision: SessionCatalogRevision::INITIAL,
            session_ids: Vec::new(),
            checkout_states: Vec::new(),
        }),
    );

    assert_eq!(applied.ended, Some(model.in_outlook(session.session.id)));
}

#[test]
fn another_sessions_deletion_leaves_the_open_one_alone() {
    let session = snapshot();
    let mut model = open_on(&session);

    let applied = lifecycle(
        &mut model,
        ManagedEvent::SessionDeleted(SessionDeleted {
            session_id: SessionId::new(),
        }),
    );

    assert!(applied.ended.is_none());
    assert!(model.open().projection().is_some());
}

#[test]
fn turning_the_outlook_while_a_prompt_is_on_its_way_lets_it_go_and_leaves_the_session() {
    let session = snapshot();
    let mut model = open_on(&session);
    write(&mut model, "Steer");
    let (_, steer) = admitted(&submit(&mut model, PromptDelivery::Steer));

    act(
        &mut model,
        ReaderAct::TurnOutlook(Outlook::Remote("studio".to_owned())),
    );

    assert_eq!(model.outlook(), &Outlook::Remote("studio".to_owned()));
    assert!(model.open().route().is_none());
    assert!(!model.submission_pending());
    assert!(
        model
            .pending_prompts(session.session.id)
            .iter()
            .all(|pending| pending.prompt.id != steer.prompt.id)
    );
}

#[test]
fn a_remote_left_brings_the_open_sessions_draft_home_and_gives_back_what_was_on_its_way() {
    let mut model = model();
    act(
        &mut model,
        ReaderAct::TurnOutlook(Outlook::Remote("studio".to_owned())),
    );
    let session = snapshot();
    let reference = model.in_outlook(session.session.id);
    act(&mut model, ReaderAct::OpenSession(reference.clone()));
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session),
            moment: moment(),
        },
    );
    write(&mut model, "Going home");
    admitted(&submit(&mut model, PromptDelivery::Steer));
    write(&mut model, " and more");

    let applied = apply(
        &mut model,
        ClientEvent::RemoteLeft {
            origin: Outlook::Remote("studio".to_owned()),
            message: "studio is gone".to_owned(),
        },
    );

    assert_eq!(applied.ended, Some(reference.clone()));
    assert!(!model.submission_pending());
    assert_eq!(model.composer_line(), Some("studio is gone"));
    assert!(model.view(&reference).is_none());
    assert!(model.drafts().holds(&DraftKey::Landing));
}

#[test]
fn a_compaction_is_refused_before_anything_is_sent_where_the_client_knows_it_must_be() {
    let mut model = model();
    let compact = |model: &mut ClientModel, refusal| {
        command(
            model,
            SemanticCommandId::SessionCompact,
            CommandSubject::View,
            CommandContext {
                compaction_refusal: refusal,
                provider_name: Some("Codex".to_owned()),
                in_sidekick_workspace: false,
            },
        )
        .transition
    };

    assert_eq!(compact(&mut model, None), ClientTransition::Continue);
    assert_eq!(
        model.composer_line(),
        Some("Open a session to compact its context")
    );

    let session = snapshot();
    let mut model = open_on(&session);
    assert_eq!(
        compact(
            &mut model,
            Some(crate::compaction::CompactionRefusal::Unsupported)
        ),
        ClientTransition::Continue
    );
    assert_eq!(
        model.composer_line(),
        Some("Codex compacts only when it chooses to, so it can't be asked to compact now")
    );
    assert_eq!(
        compact(&mut model, None),
        ClientTransition::CompactSession {
            session: model.in_outlook(session.session.id),
            request: CompactSessionRequest { instructions: None },
        }
    );
    assert_eq!(model.composer_line(), None);
}

#[test]
fn a_move_is_asked_of_the_open_session_and_its_answer_said_beneath_its_composer() {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);

    let refused = command(
        &mut model,
        SemanticCommandId::SessionMove,
        CommandSubject::Text(root().join("elsewhere").display().to_string()),
        CommandContext {
            in_sidekick_workspace: true,
            ..CommandContext::default()
        },
    );
    assert_eq!(refused.transition, ClientTransition::Continue);
    assert_eq!(
        model.composer_line(),
        Some("A sidekick's session never moves: the sidekick workspace is what makes it one")
    );

    let picker = command(
        &mut model,
        SemanticCommandId::SessionMove,
        CommandSubject::View,
        CommandContext {
            in_sidekick_workspace: false,
            ..CommandContext::default()
        },
    );
    assert_eq!(picker.opens_move_picker, Some(reference.clone()));

    let asked = command(
        &mut model,
        SemanticCommandId::SessionMove,
        CommandSubject::Text(root().join("elsewhere").display().to_string()),
        CommandContext {
            in_sidekick_workspace: false,
            ..CommandContext::default()
        },
    );
    assert!(matches!(
        asked.transition,
        ClientTransition::MoveSession {
            request: shaman_protocol::MoveSessionRequest {
                destination: MoveDestination::Directory { .. }
            },
            ..
        }
    ));
    assert!(model.is_moving(&reference));

    apply(
        &mut model,
        ClientEvent::SessionMoveFailed {
            session: reference.clone(),
            error: "no such directory".to_owned(),
        },
    );
    assert!(!model.is_moving(&reference));
    assert_eq!(model.composer_line(), Some("no such directory"));
}

/// A Session working on a Command that streams its output, at an Activity
/// of `id`.
fn running_command(id: ActivityId) -> SessionSnapshot {
    let mut session = snapshot();
    let working = turn(None, TurnStatus::Active);
    session.activities.push(Activity::Command {
        id,
        turn_id: working.id,
        status: ActivityStatus::Active,
        command: "cargo test".to_owned(),
        cwd: None,
        output: "running".to_owned(),
        output_truncated: false,
        exit_status: None,
    });
    session
        .transcript
        .push(TranscriptItem::Activity { activity_id: id });
    session.turns = vec![working];
    session
}

#[test]
fn a_command_shown_long_enough_grows_on_the_tick_and_lets_its_growth_go_once_it_settles() {
    let mut model = model();
    let mut settings = EffectiveSettings::default();
    settings.transcript.command_auto_expand = CommandAutoExpand::AfterMillis(500);
    // A lone Command stands as its own unit, not a collapsed Group's member,
    // whose growth would wait for the Group to open.
    settings.transcript.groups = shaman_protocol::GroupPosture::Off;
    apply(
        &mut model,
        ClientEvent::SettingsReported(Box::new(SettingsSnapshot {
            settings,
            pinned: Default::default(),
            diagnostics: Vec::new(),
        })),
    );
    let command = ActivityId::new();
    let session = running_command(command);
    let opened = crate::fixtures::start();
    let target = model.in_outlook(session.session.id);
    act(&mut model, ReaderAct::OpenSession(target.clone()));
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session.clone()),
            moment: moment_at(opened),
        },
    );

    apply(
        &mut model,
        ClientEvent::Tick(moment_at(opened + Duration::from_millis(100))),
    );
    let view = model.view(&target).expect("the open Session's view");
    assert!(view.can_auto_promote(command), "too soon to grow");

    apply(
        &mut model,
        ClientEvent::Tick(moment_at(opened + Duration::from_millis(600))),
    );
    let view = model.view(&target).expect("the open Session's view");
    assert!(!view.can_auto_promote(command));
    assert_eq!(view.fold_step(command, FoldStep::Folded), FoldStep::Peek);

    let mut settled = session.clone();
    settled.revision = shaman_protocol::SessionRevision(2);
    if let Activity::Command { status, .. } = &mut settled.activities[0] {
        *status = ActivityStatus::Completed;
    }
    land(&mut model, &settled);
    let view = model.view(&target).expect("the open Session's view");
    assert!(view.can_auto_promote(command), "its growth was let go");
}

#[test]
fn a_hydrating_session_renews_what_a_client_draws_from() {
    let session = snapshot();
    let mut model = model();
    let before = model.transcript_generation();

    let model = {
        let target = model.in_outlook(session.session.id);
        act(&mut model, ReaderAct::OpenSession(target));
        apply(
            &mut model,
            ClientEvent::SessionAttached {
                snapshot: Box::new(session),
                moment: moment(),
            },
        );
        model
    };

    assert_ne!(model.transcript_generation(), before);
}

#[test]
fn pressing_a_unit_opens_and_folds_it_by_the_steps_its_fold_was_drawn_with() {
    let command = ActivityId::new();
    let session = running_command(command);
    let mut model = open_on(&session);
    let view_of = |model: &ClientModel| {
        model
            .view(&model.in_outlook(session.session.id))
            .expect("the open Session's view")
            .fold_step(command, FoldStep::Folded)
    };
    let press = |on_marker, on_header, hides_content| UnitPress {
        on_marker,
        on_header,
        hides_content,
    };

    act(
        &mut model,
        ReaderAct::Press(PressedUnit::Activity {
            activity_id: command,
            fold: FoldDisclosure::Staged(FoldStep::Folded),
            press: press(false, true, true),
        }),
    );
    assert_eq!(view_of(&model), FoldStep::Peek);
    act(
        &mut model,
        ReaderAct::Press(PressedUnit::Activity {
            activity_id: command,
            fold: FoldDisclosure::Staged(FoldStep::Peek),
            press: press(true, false, true),
        }),
    );
    assert_eq!(view_of(&model), FoldStep::Expanded);
    act(
        &mut model,
        ReaderAct::Press(PressedUnit::Activity {
            activity_id: command,
            fold: FoldDisclosure::Staged(FoldStep::Expanded),
            press: press(false, false, false),
        }),
    );
    assert_eq!(
        view_of(&model),
        FoldStep::Expanded,
        "a press off the header does nothing"
    );
    act(
        &mut model,
        ReaderAct::Press(PressedUnit::Activity {
            activity_id: command,
            fold: FoldDisclosure::Staged(FoldStep::Expanded),
            press: press(false, true, false),
        }),
    );
    assert_eq!(view_of(&model), FoldStep::Folded);
}

#[test]
fn a_groups_posture_is_left_alone_while_grouping_is_off() {
    let session = snapshot();
    let mut model = model();
    let mut settings = EffectiveSettings::default();
    settings.transcript.groups = shaman_protocol::GroupPosture::Off;
    apply(
        &mut model,
        ClientEvent::SettingsReported(Box::new(SettingsSnapshot {
            settings,
            pinned: Default::default(),
            diagnostics: Vec::new(),
        })),
    );
    let target = model.in_outlook(session.session.id);
    act(&mut model, ReaderAct::OpenSession(target.clone()));
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session),
            moment: moment(),
        },
    );
    let group = ActivityId::new();
    let collapsed = model.view(&target).expect("the view").is_collapsed(group);

    let groups_toggle = |model: &mut ClientModel| {
        command(
            model,
            SemanticCommandId::TranscriptGroupsToggle,
            CommandSubject::View,
            CommandContext::default(),
        )
    };
    groups_toggle(&mut model);
    assert_eq!(
        model.view(&target).expect("the view").is_collapsed(group),
        collapsed,
        "with grouping off the posture is not flipped unseen"
    );

    let mut grouped = EffectiveSettings::default();
    grouped.transcript.groups = shaman_protocol::GroupPosture::Collapsed;
    apply(
        &mut model,
        ClientEvent::SettingsReported(Box::new(SettingsSnapshot {
            settings: grouped,
            pinned: Default::default(),
            diagnostics: Vec::new(),
        })),
    );
    groups_toggle(&mut model);
    assert_ne!(
        model.view(&target).expect("the view").is_collapsed(group),
        collapsed,
        "with grouping on it flips"
    );
}

#[test]
fn an_origins_change_passed_over_says_it_is_newer() {
    let mut model = model();
    let studio = Outlook::Remote("studio".to_owned());

    let applied = crate::fixtures::catalog(&mut model, &studio, ManagedEvent::ChangeSkipped);

    assert_eq!(applied.newer, Some(studio));
}

#[test]
fn a_replaced_server_takes_down_an_interrupt_armed_in_the_open_session() {
    let mut model = open_on(&kept_going_by_a_subagent());
    lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
    );
    act(&mut model, ReaderAct::RequestInterrupt(moment()));
    assert_eq!(
        model.composer_mode(),
        ComposerMode::InterruptConfirmation {
            turn_id: None,
            armed_at: crate::fixtures::start()
        },
        "the Subagents the snapshot shows are the model's own to read"
    );

    // The Client's half, read as the event arrives, still says work goes on
    // beneath the Session; it counts for nothing once the stop has ended it.
    apply(
        &mut model,
        ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Connected(health(SessionId::new()))),
            moment: Moment {
                now: crate::fixtures::start(),
                sessions_beneath_working: true,
            },
        },
    );

    assert!(model.open().route().is_some(), "the Session stays open");
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn the_leader_stands_across_a_replaced_server() {
    let mut model = open_on(&snapshot());
    lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
    );
    act(&mut model, ReaderAct::BeginLeader);

    lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
    );

    assert_eq!(model.composer_mode(), ComposerMode::Leader);
}

fn attach(model: &mut ClientModel, session: &SessionSnapshot) -> Applied {
    let target = model.in_outlook(session.session.id);
    act(model, ReaderAct::OpenSession(target));
    apply(
        model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session.clone()),
            moment: moment(),
        },
    )
}

#[test]
fn attaching_a_root_session_asks_to_view_it_and_a_subagents_asks_nothing() {
    let mut model = model();
    let root_session = snapshot();

    assert_eq!(
        attach(&mut model, &root_session).transition,
        ClientTransition::ViewSession(model.in_outlook(root_session.session.id))
    );

    let mut child = snapshot();
    child.session.parent = Some(root_session.session.id);
    assert_eq!(
        attach(&mut model, &child).transition,
        ClientTransition::Continue
    );
}

#[test]
fn attaching_one_session_over_another_asks_to_view_the_one_attached() {
    let first = snapshot();
    let second = snapshot();
    let mut model = open_on(&first);

    assert_eq!(
        attach(&mut model, &second).transition,
        ClientTransition::ViewSession(model.in_outlook(second.session.id))
    );
}

#[test]
fn opening_the_landing_passes_over_what_the_left_sessions_stream_still_sends() {
    let session = snapshot();
    let mut model = open_on(&session);
    write(&mut model, "left behind");

    let applied = crate::fixtures::open_landing(&mut model);
    assert!(applied.left);
    assert!(model.drafts().is_empty(&DraftKey::Landing));

    let mut later = session.clone();
    later.revision = shaman_protocol::SessionRevision(2);
    let taken = land(&mut model, &later)
        .taken
        .expect("a stream event is taken");
    assert!(!taken.landed, "the left Session's stream is passed over");
    assert!(model.open().route().is_none());
}

#[test]
fn the_sessions_a_client_lists_beneath_the_open_one_keep_an_interrupt_standing_while_it_stays_open()
{
    let beneath = |working| Moment {
        now: crate::fixtures::start(),
        sessions_beneath_working: working,
    };
    let session = snapshot();
    let mut model = open_on(&session);

    act(&mut model, ReaderAct::RequestInterrupt(beneath(false)));
    assert_eq!(
        model.composer_mode(),
        ComposerMode::Draft,
        "an idle Session with nothing working beneath it has nothing to stop"
    );

    act(&mut model, ReaderAct::RequestInterrupt(beneath(true)));
    let armed = ComposerMode::InterruptConfirmation {
        turn_id: None,
        armed_at: crate::fixtures::start(),
    };
    assert_eq!(model.composer_mode(), armed);
    apply(&mut model, ClientEvent::Tick(beneath(true)));
    assert_eq!(
        model.composer_mode(),
        armed,
        "the confirmation stands while the Sessions beneath work"
    );

    apply(&mut model, ClientEvent::Tick(beneath(false)));
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}
