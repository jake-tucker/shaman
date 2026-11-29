//! What moved into the model besides the walk through it, each held through
//! the entrance: Server events answered with errors, the Server's word on a
//! Move, an Origin's loss and its end, the lines a landing says beneath the
//! composer, what leaving a Session or turning the Outlook lets go of, the
//! composer's mode lapsing on a Server's event, and the Transcript's Folds.

use std::time::Duration;

use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, AgentSelection, ExecutionDirectory, ModelId,
    MoveDestination, MoveLocation, MoveOutcome, Outlook, PrepareCheckoutRequest, PromptDelivery,
    PromptStatus, ProviderId, SessionChange, SessionId, TranscriptItem, TurnStatus,
};

use super::*;
use crate::{
    commands::SemanticCommandId,
    draft::DraftKey,
    events::ManagedEvent,
    fixtures::{
        act, apply, catalog, command, holding, kept_going_by_a_subagent, land, model, moment,
        moment_at, open_on, recovering, root, snapshot, start, studio, submit, submit_preparing,
        turn, update, write,
    },
    keys::{ComposerMode, INTERRUPT_CONFIRMATION_TIMEOUT},
    moves::MOVE_PENDING_SAID,
    submission::ClaimState,
    transcript::FoldStep,
    view::{FoldDisclosure, PressedUnit, UnitPress},
};

fn selection(provider: &str) -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new(provider),
        model: ModelId::new("deep"),
        options: Vec::new(),
    }
}

fn preparing(applied: Applied) -> (PreparationAttempt, PromptId, PrepareCheckoutRequest) {
    match applied.transition {
        ClientTransition::PrepareCheckout {
            attempt,
            prompt_id,
            request,
        } => (attempt, prompt_id, request),
        other => panic!("expected a preparation, got {other:?}"),
    }
}

fn lifecycle_at(model: &mut ClientModel, event: ManagedEvent, moment: Moment) -> Applied {
    apply(
        model,
        ClientEvent::Lifecycle {
            event: Box::new(event),
            moment,
        },
    )
}

#[test]
fn a_preparation_answered_with_an_error_refuses_the_claim_and_a_retry_prepares_again_as_its_provider()
 {
    let mut model = model();
    act(
        &mut model,
        ReaderAct::ChooseAgentSelection(selection("claude")),
    );
    apply(
        &mut model,
        ClientEvent::LandingAgentSelectionConfirmed(selection("claude")),
    );
    write(&mut model, "Begin");
    let (attempt, prompt_id, request) = preparing(submit_preparing(&mut model));
    assert_eq!(request.prompt.text, "Begin");
    assert_eq!(
        request.provider,
        ProviderId::new("claude"),
        "the Landing's Provider is written into the intent"
    );

    let refused = apply(
        &mut model,
        ClientEvent::CheckoutPrepared {
            attempt,
            prompt_id,
            prepared: Prepared {
                id: request.id,
                destination: ExecutionDirectory {
                    path: root().join("worktree"),
                },
                ready: false,
            },
            error: Some("the branch exists".to_owned()),
        },
    );
    assert!(refused.answered);
    assert_eq!(refused.transition, ClientTransition::Continue);
    assert_eq!(
        model.provisional().map(ProvisionalSession::state),
        Some(&ClaimState::Refused {
            error: "the branch exists".to_owned()
        })
    );

    // A retry asks the Worktree not yet ready to be prepared again, under the
    // very Prompt that was refused and with a fresh attempt.
    let (again, retried_id, retried) = preparing(submit_preparing(&mut model));
    assert_eq!(retried_id, prompt_id);
    assert_ne!(again, attempt);
    assert_eq!(retried.provider, ProviderId::new("claude"));
}

#[test]
fn a_creation_refusal_not_awaited_leaves_a_standing_claim_and_its_drawing_alone() {
    let mut model = model();
    write(&mut model, "Begin");
    submit(&mut model, PromptDelivery::Steer);
    let generation = model.transcript_generation();

    let applied = apply(
        &mut model,
        ClientEvent::SessionCreationFailed {
            prompt_id: PromptId::new(),
            code: None,
            error: "someone else's".to_owned(),
        },
    );

    assert!(!applied.answered);
    assert_eq!(model.transcript_generation(), generation);
    assert!(!model.provisional().expect("the claim stands").refused());
    assert_eq!(model.composer_line(), None);
}

#[test]
fn a_move_asked_from_a_picker_is_followed_until_its_server_answers() {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);

    let asked = act(
        &mut model,
        ReaderAct::MoveTo {
            session: reference.clone(),
            destination: MoveDestination::Directory {
                path: root().join("there"),
            },
        },
    );
    assert!(matches!(
        asked.transition,
        ClientTransition::MoveSession { .. }
    ));
    assert!(model.is_moving(&reference));

    apply(
        &mut model,
        ClientEvent::SessionMoved {
            session: reference.clone(),
            outcome: Box::new(MoveOutcome::Unknown),
        },
    );
    assert!(!model.is_moving(&reference));
    assert_eq!(
        model.composer_line(),
        Some("The move came to something this Shaman does not know.")
    );
}

/// A Session with a Move under way to `further`, at an Activity of `id`.
fn moving(id: ActivityId) -> (SessionSnapshot, MoveLocation, MoveLocation) {
    let mut session = snapshot();
    let from = MoveLocation {
        execution_directory: ExecutionDirectory {
            path: root().join("here"),
        },
        branch: None,
    };
    let to = MoveLocation {
        execution_directory: ExecutionDirectory {
            path: root().join("further"),
        },
        branch: None,
    };
    session.activities.push(Activity::Move {
        id,
        status: ActivityStatus::Active,
        from: from.clone(),
        to: to.clone(),
        error: None,
        new_worktree: false,
        to_checkout: None,
        settled_at: None,
    });
    session
        .transcript
        .push(TranscriptItem::Activity { activity_id: id });
    (session, from, to)
}

#[test]
fn a_move_that_failed_as_it_settled_is_said_beneath_the_composer() {
    let id = ActivityId::new();
    let (session, from, to) = moving(id);
    let mut model = open_on(&session);

    update(
        &mut model,
        &session,
        vec![SessionChange::MoveSettled {
            activity_id: id,
            status: ActivityStatus::Failed,
            from,
            to,
            error: Some("the directory is gone".to_owned()),
        }],
    );

    assert_eq!(
        model.composer_line(),
        Some("The move to further failed: the directory is gone")
    );
}

#[test]
fn a_move_that_settled_takes_back_what_was_said_of_it_waiting() {
    let id = ActivityId::new();
    let (session, from, to) = moving(id);
    let mut model = open_on(&session);
    model.say(format!(
        "{MOVE_PENDING_SAID}{}",
        to.execution_directory.path.display()
    ));

    update(
        &mut model,
        &session,
        vec![SessionChange::MoveSettled {
            activity_id: id,
            status: ActivityStatus::Completed,
            from,
            to,
            error: None,
        }],
    );

    assert_eq!(model.composer_line(), None);
}

#[test]
fn a_remote_lost_past_its_grace_is_drawn_and_one_gone_is_not() {
    let mut model = model();
    act(&mut model, ReaderAct::TurnOutlook(studio()));

    catalog(
        &mut model,
        &studio(),
        ManagedEvent::Recovering(recovering(1)),
    );
    assert!(model.unreachable_remote().is_none(), "within its grace");

    apply(&mut model, ClientEvent::GraceElapsed(studio()));
    assert_eq!(
        model.unreachable_remote().map(|remote| remote.name),
        Some("studio")
    );

    apply(&mut model, ClientEvent::OriginGone(studio()));
    assert!(model.unreachable_remote().is_none());
}

#[test]
fn a_remote_that_failed_for_good_says_why() {
    let mut model = model();
    act(&mut model, ReaderAct::TurnOutlook(studio()));
    catalog(
        &mut model,
        &studio(),
        ManagedEvent::Recovering(recovering(1)),
    );
    apply(&mut model, ClientEvent::GraceElapsed(studio()));

    apply(
        &mut model,
        ClientEvent::RemoteFailed("studio ended the pairing".to_owned()),
    );

    assert!(model.unreachable_remote().is_none());
    assert_eq!(model.composer_line(), Some("studio ended the pairing"));
}

#[test]
fn a_pairing_ended_forgets_the_landing_selection_remembered_there() {
    let mut model = model();
    act(&mut model, ReaderAct::TurnOutlook(studio()));
    act(
        &mut model,
        ReaderAct::ChooseAgentSelection(selection("codex")),
    );
    apply(
        &mut model,
        ClientEvent::LandingAgentSelectionConfirmed(selection("codex")),
    );
    act(&mut model, ReaderAct::TurnOutlook(Outlook::Local));

    apply(&mut model, ClientEvent::PairingEnded(studio()));
    act(&mut model, ReaderAct::TurnOutlook(studio()));

    assert_eq!(model.landing_agent_selection(), None);
}

#[test]
fn an_attach_that_failed_keeps_the_route_and_says_why() {
    let mut model = model();
    let target = model.in_outlook(SessionId::new());
    act(
        &mut model,
        ReaderAct::OpenSession(target.clone(), crate::fixtures::moment()),
    );

    apply(
        &mut model,
        ClientEvent::SessionAttachFailed(crate::session::AttachFailure {
            error: "no such session".to_owned(),
            session_not_found: true,
        }),
    );

    assert_eq!(model.open().route(), Some(&target));
    assert_eq!(
        model.open().opening_error(),
        Some("Could not load session: no such session")
    );
}

#[test]
fn turning_the_outlook_leaves_the_landings_attachments_behind_as_plain_labels() {
    let mut model = model();
    let draft = model.drafts_mut().draft_mut(DraftKey::Landing);
    draft
        .insert_attachment(0..0, shaman_protocol::AttachmentId::new("picture"))
        .expect("an empty span");

    let turned = act(&mut model, ReaderAct::TurnOutlook(studio()));

    assert_eq!(turned.left_behind.in_draft.len(), 1);
    assert!(turned.left_behind.elsewhere.is_empty());
    assert_eq!(model.drafts().text(&DraftKey::Landing), "[Image 1] ");
    assert!(
        model
            .drafts()
            .bound_attachments(&DraftKey::Landing)
            .is_empty()
    );
}

#[test]
fn an_interrupts_confirmation_lapses_on_a_servers_event_as_on_the_tick() {
    let mut session = snapshot();
    session.turns = vec![turn(None, TurnStatus::Active)];
    let mut model = open_on(&session);
    act(&mut model, ReaderAct::RequestInterrupt(moment()));

    let late = moment_at(start() + INTERRUPT_CONFIRMATION_TIMEOUT + Duration::from_millis(1));
    lifecycle_at(&mut model, ManagedEvent::Connecting, late);
    assert_eq!(model.composer_mode(), ComposerMode::Draft);

    act(&mut model, ReaderAct::RequestInterrupt(late));
    apply(
        &mut model,
        ClientEvent::Catalog {
            origin: Outlook::Local,
            event: Box::new(ManagedEvent::ChangeSkipped),
            moment: moment_at(
                start() + 2 * INTERRUPT_CONFIRMATION_TIMEOUT + Duration::from_millis(2),
            ),
        },
    );
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn an_interrupt_for_subagents_alone_stands_while_they_work_and_lapses_once_they_settle() {
    let session = kept_going_by_a_subagent();
    let mut model = open_on(&session);
    act(&mut model, ReaderAct::RequestInterrupt(moment()));
    assert!(matches!(
        model.composer_mode(),
        ComposerMode::InterruptConfirmation { turn_id: None, .. }
    ));

    let mut settled = session.clone();
    settled.revision = shaman_protocol::SessionRevision(session.revision.0 + 1);
    if let Activity::Subagent { status, .. } = &mut settled.activities[0] {
        *status = ActivityStatus::Completed;
    }
    land(&mut model, &settled);

    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn a_replaced_server_lets_go_of_the_selection_asked_and_its_reading_settles_the_steers_and_refusals()
 {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    crate::fixtures::own_server_answers(&mut model, SessionId::new());
    write(&mut model, "A steer");
    let ClientTransition::AdmitPrompt { request: steer, .. } =
        submit(&mut model, PromptDelivery::Steer).transition
    else {
        panic!("the steer goes to the open Session");
    };
    let held = holding(
        &session,
        &steer.prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    land(&mut model, &held);
    write(&mut model, "Refused");
    let ClientTransition::AdmitPrompt {
        request: refused, ..
    } = submit(&mut model, PromptDelivery::Queue).transition
    else {
        panic!("the Prompt goes to the open Session");
    };
    apply(
        &mut model,
        ClientEvent::PromptAdmissionFailed {
            session: reference.clone(),
            prompt_id: refused.prompt.id,
            error: "busy".to_owned(),
        },
    );
    act(
        &mut model,
        ReaderAct::ChooseAgentSelection(selection("codex")),
    );
    assert!(model.selection_update_pending());

    crate::fixtures::replace_own_server(&mut model);

    assert!(!model.selection_update_pending());
    assert_eq!(
        model.drafts().text(&DraftKey::Session(reference.clone())),
        "Refused",
        "the open Session keeps its draft"
    );
    assert_eq!(
        model.pending_prompts(session.session.id).len(),
        1,
        "the steer waits for the new Server's reading to say what became of it"
    );

    // The new Server withdrew the steer as it settled the stop, and does not
    // hold the refused Prompt: the steer comes back behind the draft, and the
    // refusal stays the draft's to send again.
    let mut restored = held.clone();
    restored.revision = shaman_protocol::SessionRevision(held.revision.0 + 1);
    restored.prompts[0].status = PromptStatus::Cancelled;
    land(&mut model, &restored);

    assert!(model.pending_prompts(session.session.id).is_empty());
    let draft = model.drafts_mut().draft_mut(DraftKey::Session(reference));
    assert_eq!(draft.text(), "Refused");
    assert!(draft.recall_previous().is_some());
    assert_eq!(draft.text(), "A steer");
}

#[test]
fn a_deleted_session_lets_go_of_every_steer_and_refusal_asked_of_it() {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    write(&mut model, "A steer");
    let ClientTransition::AdmitPrompt { request: steer, .. } =
        submit(&mut model, PromptDelivery::Steer).transition
    else {
        panic!("the steer goes to the open Session");
    };
    let waiting = holding(
        &session,
        &steer.prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    land(&mut model, &waiting);
    write(&mut model, "Refused");
    let ClientTransition::AdmitPrompt {
        request: refused, ..
    } = submit(&mut model, PromptDelivery::Queue).transition
    else {
        panic!("the Prompt goes to the open Session");
    };
    apply(
        &mut model,
        ClientEvent::PromptAdmissionFailed {
            session: reference.clone(),
            prompt_id: refused.prompt.id,
            error: "busy".to_owned(),
        },
    );

    lifecycle_at(
        &mut model,
        ManagedEvent::SessionDeleted(shaman_protocol::SessionDeleted {
            session_id: session.session.id,
        }),
        moment(),
    );

    assert!(model.pending_prompts(session.session.id).is_empty());
    assert!(!model.drafts().holds(&DraftKey::Session(reference)));
}

/// Turning the Outlook away and back leaves the Session as going to the
/// Landing does, and keeps the steers followed there, as that does, to settle
/// when the Session is next read.
#[test]
fn turning_the_outlook_keeps_the_steers_followed_on_the_server_turned_from() {
    let session = snapshot();
    let mut model = open_on(&session);
    write(&mut model, "A steer");
    let ClientTransition::AdmitPrompt { request: steer, .. } =
        submit(&mut model, PromptDelivery::Steer).transition
    else {
        panic!("the steer goes to the open Session");
    };
    land(
        &mut model,
        &holding(
            &session,
            &steer.prompt,
            PromptDelivery::Steer,
            PromptStatus::Pending,
        ),
    );

    act(&mut model, ReaderAct::TurnOutlook(studio()));
    act(&mut model, ReaderAct::TurnOutlook(Outlook::Local));

    assert_eq!(
        model
            .pending_prompts(session.session.id)
            .iter()
            .map(|pending| pending.prompt.id)
            .collect::<Vec<_>>(),
        vec![steer.prompt.id]
    );
}

/// A settled Turn holding a Command that ran to its end, at an Activity of
/// `id`.
fn finished_command(id: ActivityId) -> (SessionSnapshot, shaman_protocol::TurnId) {
    let mut session = snapshot();
    let settled = turn(None, TurnStatus::Completed);
    session.activities.push(Activity::Command {
        read: None,
        id,
        turn_id: settled.id,
        status: ActivityStatus::Completed,
        command: "cargo build".to_owned(),
        cwd: None,
        output: "done".to_owned(),
        output_truncated: false,
        exit_status: Some(0),
    });
    session
        .transcript
        .push(TranscriptItem::Activity { activity_id: id });
    let turn_id = settled.id;
    session.turns = vec![settled];
    (session, turn_id)
}

#[test]
fn a_binary_fold_opens_where_it_holds_content_back_and_folds_at_its_open_header() {
    let id = ActivityId::new();
    let (session, _) = finished_command(id);
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    let press = |model: &mut ClientModel, folded, on_header, hides_content| {
        act(
            model,
            ReaderAct::Press(PressedUnit::Activity {
                activity_id: id,
                fold: FoldDisclosure::Binary { folded },
                press: UnitPress {
                    on_marker: false,
                    on_header,
                    hides_content,
                },
            }),
        );
    };
    let step = |model: &ClientModel| {
        model
            .view(&reference)
            .expect("the open view")
            .fold_step(id, FoldStep::Folded)
    };

    press(&mut model, true, true, true);
    assert_eq!(step(&model), FoldStep::Expanded);
    press(&mut model, false, false, false);
    assert_eq!(
        step(&model),
        FoldStep::Expanded,
        "a press off the header does nothing"
    );
    press(&mut model, false, true, false);
    assert_eq!(step(&model), FoldStep::Folded);
}

#[test]
fn a_group_pressed_opens_where_it_holds_members_back_and_collapses_at_its_open_header() {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    let group = ActivityId::new();
    let press = |model: &mut ClientModel, on_header, hides_content| {
        act(
            model,
            ReaderAct::Press(PressedUnit::Group {
                group_id: group,
                press: UnitPress {
                    on_marker: false,
                    on_header,
                    hides_content,
                },
            }),
        );
    };
    let collapsed = |model: &ClientModel| {
        model
            .view(&reference)
            .expect("the open view")
            .is_collapsed(group)
    };
    assert!(collapsed(&model), "Groups open collapsed");

    press(&mut model, true, true);
    assert!(!collapsed(&model));
    press(&mut model, true, false);
    assert!(collapsed(&model));
}

#[test]
fn a_turn_toggled_and_the_fold_and_turn_postures_flipped_move_the_open_view() {
    let id = ActivityId::new();
    let (session, turn_id) = finished_command(id);
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    act(&mut model, ReaderAct::BeginLeader);

    command(
        &mut model,
        SemanticCommandId::TranscriptTurnToggle,
        CommandSubject::Turn(turn_id),
        CommandContext::default(),
    );
    assert!(
        !model
            .view(&reference)
            .expect("the view")
            .is_turn_folded(turn_id),
        "the settled Turn opens"
    );
    assert_eq!(
        model.composer_mode(),
        ComposerMode::Leader,
        "a Turn's toggle leaves the keys where they are"
    );

    command(
        &mut model,
        SemanticCommandId::TranscriptTurnsToggle,
        CommandSubject::View,
        CommandContext::default(),
    );
    assert_eq!(
        model.composer_mode(),
        ComposerMode::Draft,
        "a posture's toggle gives the keys back"
    );

    let before = model
        .view(&reference)
        .expect("the view")
        .fold_step(id, FoldStep::Folded);
    command(
        &mut model,
        SemanticCommandId::TranscriptFoldsToggle,
        CommandSubject::View,
        CommandContext::default(),
    );
    assert_ne!(
        model
            .view(&reference)
            .expect("the view")
            .fold_step(id, FoldStep::Folded),
        before
    );
}

#[test]
fn a_command_that_is_not_the_models_moves_nothing() {
    let session = snapshot();
    let mut model = open_on(&session);
    act(&mut model, ReaderAct::BeginLeader);

    let applied = command(
        &mut model,
        SemanticCommandId::SessionContext,
        CommandSubject::View,
        CommandContext::default(),
    );

    assert!(!SemanticSessionCommand::acts_on_session(
        SemanticCommandId::SessionContext
    ));
    assert_eq!(applied.transition, ClientTransition::Continue);
    assert_eq!(model.composer_mode(), ComposerMode::Leader);
}
