//! The Client's own Server replaced, crashed and started again, or stopped
//! and started by the reader, through the model's one entrance, each in the
//! order the managed client tells it: the stream is lost (`Recovering`),
//! what the next Server's catalog and the open Session's stream say may land
//! before it is heard to answer, and then it answers (`Connected`). A
//! desktop app's run that ends instead tells the model the Server was lost,
//! and the next run connects afresh (`Connecting`) before it answers.
//!
//! The reader stays in the open Session, which its stream reads afresh from
//! the new Server; only a Session the Server now answering does not hold
//! sends them to the Landing, with their draft.

use shaman_protocol::{
    Activity, ActivityId, Origin, PrepareCheckoutRequest, PromptDelivery, PromptId, PromptStatus,
    SessionCatalogRevision, SessionCatalogSnapshot, SessionDeleted, SessionId, SessionReference,
    SessionRevision, SessionSnapshot, TranscriptItem, TurnStatus, WorkspacePaths,
};

use super::*;
use crate::{
    connection::Lifecycle,
    draft::DraftKey,
    events::ManagedEvent,
    fixtures::{
        act, apply, catalog, holding, kept_going_by_a_subagent, land, lose_own_server, model,
        moment, open_on, own_lifecycle, own_server_answers, replace_own_server, snapshot, submit,
        turn, write,
    },
    keys::ComposerMode,
    submission::{PreparationAttempt, PreparationFailure, ProvisionalSession},
};

/// A Session whose Turn works.
fn working() -> SessionSnapshot {
    let mut session = snapshot();
    session.turns = vec![turn(None, TurnStatus::Active)];
    session.session.working_since = Some(shaman_protocol::SessionTimestamp(1_000));
    session
}

/// A model with `session` open, its own Server having answered once as
/// `instance`.
fn reading(session: &SessionSnapshot, instance: SessionId) -> ClientModel {
    let mut model = open_on(session);
    own_server_answers(&mut model, instance);
    model
}

/// `session` as the next Server reads it: idle, its Turn failed, and every
/// Prompt still waiting withdrawn.
fn as_restored(session: &SessionSnapshot) -> SessionSnapshot {
    let mut restored = session.clone();
    restored.revision = SessionRevision(session.revision.0 + 1);
    restored.session.working_since = None;
    for turn in &mut restored.turns {
        if turn.status == TurnStatus::Active {
            turn.status = TurnStatus::Failed;
        }
    }
    for prompt in &mut restored.prompts {
        if prompt.status == PromptStatus::Pending {
            prompt.status = PromptStatus::Cancelled;
        }
    }
    restored
}

/// The reader queues `text` in the open Session `session`, which reports it
/// waiting: answers the Session holding it.
fn queue(model: &mut ClientModel, session: &SessionSnapshot, text: &str) -> SessionSnapshot {
    write(model, text);
    let ClientTransition::AdmitPrompt { request, .. } =
        submit(model, PromptDelivery::Queue).transition
    else {
        panic!("a Prompt written in a working Session asks for its admission");
    };
    let held = holding(
        session,
        &request.prompt,
        PromptDelivery::Queue,
        PromptStatus::Pending,
    );
    land(model, &held);
    held
}

/// A catalog snapshot holding none of the Sessions.
fn holding_none() -> ManagedEvent {
    ManagedEvent::SessionCatalogReconciled(SessionCatalogSnapshot {
        workspace_paths: WorkspacePaths::default(),
        revision: SessionCatalogRevision::INITIAL,
        session_ids: Vec::new(),
        checkout_states: Vec::new(),
    })
}

fn draft_of(model: &ClientModel, session: &SessionSnapshot) -> DraftKey {
    DraftKey::Session(model.on_landing_origin(session.session.id))
}

/// What the Transcript's own rows say of errors.
fn errors_said(model: &ClientModel) -> Vec<String> {
    let rows = model.transcript_rows().expect("the Session is read").len();
    (0..rows)
        .filter_map(|index| {
            model.read_transcript_unit(index, |unit| match unit {
                crate::transcript::TranscriptUnit::Activity(Activity::Error { text, .. }) => {
                    Some(text.clone())
                }
                _ => None,
            })
        })
        .flatten()
        .collect()
}

fn studio() -> Origin {
    Origin::Remote("studio".to_owned())
}

#[test]
fn a_replaced_server_keeps_the_reader_in_the_open_session_with_its_draft() {
    let session = working();
    let working_turn = session.turns[0].id;
    let mut model = model();
    own_server_answers(&mut model, SessionId::new());
    act(
        &mut model,
        ReaderAct::ChooseAgentSelection(shaman_protocol::AgentSelection {
            provider: shaman_protocol::ProviderId::new("codex"),
            model: shaman_protocol::ModelId::new("slow"),
            options: Vec::new(),
        }),
    );
    crate::fixtures::open_at(&mut model, Origin::Local, &session);
    let reference = model.on_landing_origin(session.session.id);
    write(&mut model, "half written");
    act(
        &mut model,
        ReaderAct::ChooseAgentSelection(shaman_protocol::AgentSelection {
            provider: shaman_protocol::ProviderId::new("codex"),
            model: shaman_protocol::ModelId::new("fast"),
            options: Vec::new(),
        }),
    );

    let lost = lose_own_server(&mut model);
    assert_eq!(lost.ended, None);
    let applied = own_server_answers(&mut model, SessionId::new());

    assert_eq!(
        applied.lifecycle,
        Some(Lifecycle::Replaced { asked: false }),
        "a new instance this Client did not ask for"
    );
    assert_eq!(applied.ended, None);
    assert_eq!(applied.transition, ClientTransition::Continue);
    assert_eq!(model.open().route(), Some(&reference));
    assert!(model.view(&reference).is_some());
    assert!(
        !model.selection_update_pending(),
        "what was asked of the old Server is the new one's reading to say"
    );
    assert_eq!(
        model.drafts().text(&DraftKey::Session(reference.clone())),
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
    let mut restored = as_restored(&session);
    let error = ActivityId::new();
    restored.activities.push(Activity::Error {
        id: error,
        turn_id: working_turn,
        text: "The server stopped before this Turn finished.".to_owned(),
    });
    restored
        .transcript
        .push(TranscriptItem::Activity { activity_id: error });
    land(&mut model, &restored);

    assert_eq!(
        errors_said(&model),
        ["The server stopped before this Turn finished."]
    );
    assert_eq!(model.composer_line(), None);
    assert_eq!(
        model.drafts().text(&DraftKey::Session(reference)),
        "half written"
    );
}

#[test]
fn a_new_instance_this_client_asked_for_raises_no_notice_and_the_next_unasked_one_does() {
    let mut model = model();
    own_server_answers(&mut model, SessionId::new());

    model.note_new_instance_asked();
    let asked = replace_own_server(&mut model);
    assert_eq!(asked.lifecycle, Some(Lifecycle::Replaced { asked: true }));

    let unasked = replace_own_server(&mut model);
    assert_eq!(
        unasked.lifecycle,
        Some(Lifecycle::Replaced { asked: false }),
        "the ask was answered by the instance before"
    );
}

#[test]
fn an_ask_answered_by_the_same_instance_is_spent_all_the_same() {
    let mut model = model();
    let instance = SessionId::new();
    own_server_answers(&mut model, instance);
    lose_own_server(&mut model);

    model.note_new_instance_asked();
    let same = own_server_answers(&mut model, instance);
    assert_eq!(same.lifecycle, Some(Lifecycle::Connected));

    let unasked = replace_own_server(&mut model);
    assert_eq!(
        unasked.lifecycle,
        Some(Lifecycle::Replaced { asked: false })
    );
}

#[test]
fn a_first_answer_replaces_none() {
    let mut model = model();

    let applied = own_server_answers(&mut model, SessionId::new());

    assert_eq!(applied.lifecycle, Some(Lifecycle::Connected));
}

/// The new Server's stream may read the open Session before the Client hears
/// that Server answer, since the managed client points at it first. That
/// reading is the one fresh reading of the loss: the Prompt it withdrew comes
/// back once, and a deletion the Server answering now reports later is a
/// deletion, not a Session it never held.
#[test]
fn a_reading_from_the_new_server_before_it_is_heard_to_answer_counts_once() {
    let session = working();
    let mut model = reading(&session, SessionId::new());
    let key = draft_of(&model, &session);
    let held = queue(&mut model, &session, "Queued");

    lose_own_server(&mut model);
    land(&mut model, &as_restored(&held));
    assert_eq!(
        model.drafts().text(&key),
        "Queued",
        "given back by the reading"
    );
    let given = model.drafts().get(&key).map(|draft| draft.handed_back());
    own_server_answers(&mut model, SessionId::new());
    let mut later = as_restored(&held);
    later.revision = SessionRevision(later.revision.0 + 1);
    land(&mut model, &later);
    assert_eq!(
        model.drafts().get(&key).map(|draft| draft.handed_back()),
        given,
        "and not again"
    );

    let applied = own_lifecycle(
        &mut model,
        ManagedEvent::SessionDeleted(SessionDeleted {
            session_id: session.session.id,
        }),
    );
    assert!(applied.ended.is_some());
    assert_eq!(
        model.composer_line(),
        Some("Session ended because it was deleted"),
        "the Server it was read from deleted it"
    );
}

#[test]
fn a_session_the_new_server_does_not_hold_sends_its_reader_to_the_landing_with_the_draft() {
    let session = working();
    let mut model = reading(&session, SessionId::new());
    let reference = model.on_landing_origin(session.session.id);
    queue(&mut model, &session, "Queued");
    write(&mut model, "half written");

    lose_own_server(&mut model);
    // The new Server's catalog, read before it is heard to answer.
    let reconciled = own_lifecycle(&mut model, holding_none());
    assert!(
        reconciled.ended.is_none(),
        "judged only once it is known which Server answers"
    );
    assert_eq!(model.open().route(), Some(&reference));
    let applied = own_server_answers(&mut model, SessionId::new());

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
        Some("Session ended because the server now running does not hold it")
    );
    assert!(!model.drafts().holds(&DraftKey::Session(reference)));
}

#[test]
fn a_session_deleted_while_the_same_instance_was_lost_was_deleted() {
    let session = snapshot();
    let instance = SessionId::new();
    let mut model = reading(&session, instance);
    let reference = model.on_landing_origin(session.session.id);
    write(&mut model, "Never sent");

    lose_own_server(&mut model);
    // The catalog, read again, tells of the deletion before the Client hears
    // the same instance answer.
    own_lifecycle(
        &mut model,
        ManagedEvent::SessionDeleted(SessionDeleted {
            session_id: session.session.id,
        }),
    );
    let applied = own_server_answers(&mut model, instance);

    assert_eq!(applied.ended, Some(reference.clone()));
    assert_eq!(
        model.composer_line(),
        Some("Session ended because it was deleted")
    );
    assert!(model.drafts().is_empty(&DraftKey::Landing));
    assert!(!model.drafts().holds(&DraftKey::Session(reference)));
}

#[test]
fn a_remotes_session_deleted_while_that_remote_was_lost_was_deleted() {
    let mut model = model();
    own_server_answers(&mut model, SessionId::new());
    catalog(&mut model, &studio(), ManagedEvent::RemoteRecovered);
    act(&mut model, ReaderAct::MoveLanding(studio()));
    let session = snapshot();
    let reference = model.on_landing_origin(session.session.id);
    act(
        &mut model,
        ReaderAct::OpenSession(reference.clone(), crate::fixtures::moment()),
    );
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session.clone()),
            moment: moment(),
        },
    );
    write(&mut model, "Never sent");

    catalog(
        &mut model,
        &studio(),
        ManagedEvent::Recovering(crate::fixtures::recovering(1)),
    );
    let applied = catalog(
        &mut model,
        &studio(),
        ManagedEvent::SessionDeleted(SessionDeleted {
            session_id: session.session.id,
        }),
    );

    assert_eq!(applied.ended, Some(reference));
    assert_eq!(
        model.composer_line(),
        Some("Session ended because it was deleted"),
        "a Remote's Server was not restarted"
    );
    assert!(model.drafts().is_empty(&DraftKey::Landing));
}

/// A desktop app's run that ends tells the model its Server was lost; the
/// next run connects afresh and its Server answers. One the reader started,
/// another instance, is a replacement they asked for, and the reopening's
/// reading gives back what that stop withdrew.
#[test]
fn a_server_started_after_a_run_ended_is_judged_against_the_one_read_from() {
    let session = working();
    let mut model = reading(&session, SessionId::new());
    let key = draft_of(&model, &session);
    let held = queue(&mut model, &session, "Queued");

    model.note_own_server_lost();
    model.note_new_instance_asked();
    own_lifecycle(&mut model, ManagedEvent::Connecting);
    let applied = own_server_answers(&mut model, SessionId::new());
    assert_eq!(applied.lifecycle, Some(Lifecycle::Replaced { asked: true }));
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(as_restored(&held)),
            moment: moment(),
        },
    );

    assert_eq!(model.drafts().text(&key), "Queued", "given back once");
}

#[test]
fn the_same_instance_answering_a_new_run_stopped_nothing() {
    let session = working();
    let instance = SessionId::new();
    let mut model = reading(&session, instance);
    let key = draft_of(&model, &session);
    let held = queue(&mut model, &session, "Queued");

    model.note_own_server_lost();
    own_lifecycle(&mut model, ManagedEvent::Connecting);
    let applied = own_server_answers(&mut model, instance);
    assert_eq!(applied.lifecycle, Some(Lifecycle::Connected));
    // Another Client cancelled it meanwhile.
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(as_restored(&held)),
            moment: moment(),
        },
    );

    assert!(
        model.drafts().is_empty(&key),
        "nothing was stopped to give back"
    );
}

#[test]
fn a_reopening_the_new_server_does_not_hold_sends_its_reader_to_the_landing() {
    let session = snapshot();
    let mut model = reading(&session, SessionId::new());
    let reference = model.on_landing_origin(session.session.id);
    write(&mut model, "half written");

    model.note_own_server_lost();
    model.note_new_instance_asked();
    own_lifecycle(&mut model, ManagedEvent::Connecting);
    own_server_answers(&mut model, SessionId::new());
    let applied = apply(
        &mut model,
        ClientEvent::SessionAttachFailed(crate::session::AttachFailure {
            error: "Session not found".to_owned(),
            session_not_found: true,
            remote_unreachable: false,
        }),
    );

    assert_eq!(applied.ended, Some(reference));
    assert!(model.open().route().is_none());
    assert_eq!(model.drafts().text(&DraftKey::Landing), "half written");
    assert_eq!(
        model.composer_line(),
        Some("Session ended because the server now running does not hold it")
    );
}

#[test]
fn a_session_on_its_way_that_the_new_server_does_not_hold_ends_saying_nothing_of_loading() {
    let session = snapshot();
    let mut model = reading(&session, SessionId::new());
    let reference = model.on_landing_origin(session.session.id);

    model.note_own_server_lost();
    model.note_new_instance_asked();
    own_lifecycle(&mut model, ManagedEvent::Connecting);
    own_server_answers(&mut model, SessionId::new());
    // The reader opens it again, and it is on its way, quiet until it says so.
    act(
        &mut model,
        ReaderAct::OpenSession(reference.clone(), crate::fixtures::moment()),
    );
    assert!(model.open().loading_deadline().is_some());
    let applied = apply(
        &mut model,
        ClientEvent::SessionAttachFailed(crate::session::AttachFailure {
            error: "Session not found".to_owned(),
            session_not_found: true,
            remote_unreachable: false,
        }),
    );

    assert_eq!(applied.ended, Some(reference), "ended, not held");
    assert_eq!(
        model.open().loading(),
        crate::session::OpeningLoading::Quiet,
        "nothing on its way says it is loading"
    );
    assert_eq!(model.open().loading_deadline(), None, "nothing to wake for");
}

#[test]
fn a_reopening_the_same_server_does_not_hold_says_it_could_not_load() {
    let session = snapshot();
    let instance = SessionId::new();
    let mut model = reading(&session, instance);
    let reference = model.on_landing_origin(session.session.id);

    model.note_own_server_lost();
    own_lifecycle(&mut model, ManagedEvent::Connecting);
    own_server_answers(&mut model, instance);
    let applied = apply(
        &mut model,
        ClientEvent::SessionAttachFailed(crate::session::AttachFailure {
            error: "Session not found".to_owned(),
            session_not_found: true,
            remote_unreachable: false,
        }),
    );

    assert!(applied.ended.is_none());
    assert_eq!(model.open().route(), Some(&reference));
    assert_eq!(
        model.open().opening_error(),
        Some("Could not load session: Session not found")
    );
}

#[test]
fn an_attach_cut_off_with_its_server_is_asked_again_as_a_server_answers() {
    let mut model = model();
    own_server_answers(&mut model, SessionId::new());
    let session = snapshot();
    let reference = model.on_landing_origin(session.session.id);
    act(
        &mut model,
        ReaderAct::OpenSession(reference.clone(), crate::fixtures::moment()),
    );

    lose_own_server(&mut model);
    apply(
        &mut model,
        ClientEvent::SessionAttachFailed(crate::session::AttachFailure {
            error: "connection reset".to_owned(),
            session_not_found: false,
            remote_unreachable: false,
        }),
    );
    let applied = own_server_answers(&mut model, SessionId::new());

    assert_eq!(applied.reattach, Some(reference.clone()));
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session),
            moment: moment(),
        },
    );
    assert_eq!(model.open().reference(), Some(&reference));
    assert_eq!(model.open().opening_error(), None);
}

#[test]
fn an_attach_cut_off_with_its_server_is_not_asked_again_once_its_route_is_left() {
    let mut model = model();
    own_server_answers(&mut model, SessionId::new());
    let reference = model.on_landing_origin(SessionId::new());
    act(
        &mut model,
        ReaderAct::OpenSession(reference, crate::fixtures::moment()),
    );
    lose_own_server(&mut model);
    apply(
        &mut model,
        ClientEvent::SessionAttachFailed(crate::session::AttachFailure {
            error: "connection reset".to_owned(),
            session_not_found: false,
            remote_unreachable: false,
        }),
    );
    act(
        &mut model,
        ReaderAct::Command(SemanticSessionCommand::on_view(
            crate::commands::SemanticCommandId::SessionNew,
        )),
    );

    let applied = own_server_answers(&mut model, SessionId::new());

    assert_eq!(applied.reattach, None);
}

/// The Server that replaced this machine's own is lost in turn before the
/// open Session is read from it, and answers again as itself: the Session is
/// still one read from the first, so its reading gives back what the stop
/// withdrew all the same.
#[test]
fn a_second_loss_before_the_reading_keeps_what_the_replacement_owes() {
    let session = working();
    let mut model = reading(&session, SessionId::new());
    let key = draft_of(&model, &session);
    let held = queue(&mut model, &session, "Queued");

    lose_own_server(&mut model);
    let replacement = SessionId::new();
    own_server_answers(&mut model, replacement);
    lose_own_server(&mut model);
    let again = own_server_answers(&mut model, replacement);
    assert_eq!(again.lifecycle, Some(Lifecycle::Connected));
    land(&mut model, &as_restored(&held));

    assert_eq!(model.drafts().text(&key), "Queued", "given back");
}

/// As above, where the Server that replaced it does not hold the Session:
/// its catalog, read again before it answers as itself, says so, and the
/// reader goes to the Landing with their draft rather than losing it to a
/// deletion.
#[test]
fn a_second_loss_before_the_reading_still_judges_a_session_not_held() {
    let session = snapshot();
    let mut model = reading(&session, SessionId::new());
    let reference = model.on_landing_origin(session.session.id);
    write(&mut model, "half written");

    lose_own_server(&mut model);
    let replacement = SessionId::new();
    own_server_answers(&mut model, replacement);
    lose_own_server(&mut model);
    own_lifecycle(&mut model, holding_none());
    let applied = own_server_answers(&mut model, replacement);

    assert_eq!(applied.ended, Some(reference));
    assert_eq!(model.drafts().text(&DraftKey::Landing), "half written");
    assert_eq!(
        model.composer_line(),
        Some("Session ended because the server now running does not hold it")
    );
}

/// The route `reference` the reader opens, whose attach fails, the Server
/// saying it holds no such Session.
fn open_not_found(model: &mut ClientModel, reference: &SessionReference) -> Applied {
    act(
        model,
        ReaderAct::OpenSession(reference.clone(), crate::fixtures::moment()),
    );
    apply(
        model,
        ClientEvent::SessionAttachFailed(crate::session::AttachFailure {
            error: "Session not found".to_owned(),
            session_not_found: true,
            remote_unreachable: false,
        }),
    )
}

/// A Session this Client never read from the Server that went is no more
/// than missing from the one that replaced it: its route stands, saying it
/// could not load, as any opening that fails does.
#[test]
fn a_session_opened_after_a_replacement_that_is_not_found_stands_saying_it_could_not_load() {
    let mut model = reading(&snapshot(), SessionId::new());
    replace_own_server(&mut model);
    let other = model.on_landing_origin(SessionId::new());

    let applied = open_not_found(&mut model, &other);

    assert!(applied.ended.is_none());
    assert_eq!(model.open().route(), Some(&other));
    assert_eq!(
        model.open().opening_error(),
        Some("Could not load session: Session not found")
    );
}

/// The Session the reader stayed in, once read afresh from the Server that
/// replaced its own, is judged held: a later opening of it that is not found
/// says it could not load.
#[test]
fn a_session_read_afresh_after_a_replacement_is_judged_held_for_good() {
    let session = snapshot();
    let mut model = reading(&session, SessionId::new());
    let reference = model.on_landing_origin(session.session.id);
    replace_own_server(&mut model);
    let mut read = session.clone();
    read.revision = SessionRevision(session.revision.0 + 1);
    land(&mut model, &read);
    crate::fixtures::open_landing(&mut model);

    let applied = open_not_found(&mut model, &reference);

    assert!(applied.ended.is_none());
    assert_eq!(model.open().route(), Some(&reference));
}

/// A Session this Client followed a Prompt in as its Server went, though not
/// open, was read from that Server: opened after the replacement and not
/// found, the new Server does not hold it, and the Prompt comes back with
/// its reader's draft at the Landing.
#[test]
fn a_session_followed_as_its_server_went_and_not_found_after_is_not_held() {
    let session = working();
    let mut model = reading(&session, SessionId::new());
    let reference = model.on_landing_origin(session.session.id);
    queue(&mut model, &session, "Queued");
    crate::fixtures::open_landing(&mut model);

    replace_own_server(&mut model);
    let applied = open_not_found(&mut model, &reference);

    assert_eq!(applied.ended, Some(reference));
    assert_eq!(
        model.composer_line(),
        Some("Session ended because the server now running does not hold it")
    );
    assert_eq!(model.drafts().text(&DraftKey::Landing), "Queued");
}

/// The open Session's own stream, read again of the new Server after it is
/// heard to answer, says the Session is missing: that lands as the catalog's
/// news of this machine's Server, and the new Server does not hold it.
#[test]
fn a_session_its_own_stream_finds_missing_after_the_new_server_answers_is_not_held() {
    let session = snapshot();
    let mut model = reading(&session, SessionId::new());
    let reference = model.on_landing_origin(session.session.id);
    write(&mut model, "half written");

    replace_own_server(&mut model);
    let applied = catalog(
        &mut model,
        &Origin::Local,
        ManagedEvent::SessionDeleted(SessionDeleted {
            session_id: session.session.id,
        }),
    );

    assert_eq!(applied.ended, Some(reference));
    assert_eq!(model.drafts().text(&DraftKey::Landing), "half written");
    assert_eq!(
        model.composer_line(),
        Some("Session ended because the server now running does not hold it")
    );
}

/// The reader submits from the Landing with a new Worktree intended: a
/// preparation is asked, and answers its attempt, its Prompt and the request.
fn preparing(model: &mut ClientModel) -> (PreparationAttempt, PromptId, PrepareCheckoutRequest) {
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

/// What `applied` asks again of a preparation, where it asks one.
fn asked_again(
    applied: &Applied,
) -> Option<(PreparationAttempt, PromptId, PrepareCheckoutRequest)> {
    match &applied.transition {
        ClientTransition::PrepareCheckout {
            attempt,
            prompt_id,
            request,
        } => Some((*attempt, *prompt_id, request.clone())),
        _ => None,
    }
}

/// The preparation `attempt` fails as `failure` says.
fn failing(
    model: &mut ClientModel,
    attempt: PreparationAttempt,
    prompt_id: PromptId,
    failure: PreparationFailure,
) -> Applied {
    apply(
        model,
        ClientEvent::CheckoutPreparationFailed {
            attempt,
            prompt_id,
            failure,
        },
    )
}

/// The preparation `attempt` is cut off with this machine's Server: no
/// Server was reached to answer it.
fn fail(model: &mut ClientModel, attempt: PreparationAttempt, prompt_id: PromptId) -> Applied {
    failing(
        model,
        attempt,
        prompt_id,
        PreparationFailure {
            error: "Shaman's server could not be reached".to_owned(),
            server_not_reached: true,
            forbidden: false,
        },
    )
}

#[test]
fn a_worktree_preparation_in_progress_is_asked_again_of_a_replaced_server() {
    let mut model = model();
    own_server_answers(&mut model, SessionId::new());
    let (first, prompt_id, request) = preparing(&mut model);

    let applied = replace_own_server(&mut model);

    let (attempt, asked_for, asked) =
        asked_again(&applied).expect("the preparation is asked again");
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
    assert!(!fail(&mut model, first, prompt_id).answered);
    assert!(model.awaits_preparation(attempt, prompt_id));
}

#[test]
fn a_preparation_that_fails_as_its_server_goes_away_is_asked_again_when_it_answers() {
    let mut model = model();
    let instance = SessionId::new();
    own_server_answers(&mut model, instance);
    let (first, prompt_id, request) = preparing(&mut model);

    lose_own_server(&mut model);
    let failed = fail(&mut model, first, prompt_id);
    assert!(failed.released.is_none(), "the claim is not let go of");
    assert!(model.provisional().is_some());
    assert!(model.drafts().is_empty(&DraftKey::Landing));

    let applied = own_server_answers(&mut model, instance);

    let (_, asked_for, asked) = asked_again(&applied).expect("the preparation is asked again");
    assert_eq!(asked_for, prompt_id);
    assert_eq!(asked, request);
}

#[test]
fn a_preparation_in_progress_at_the_same_instance_answering_again_is_left_to_its_answer() {
    let mut model = model();
    let instance = SessionId::new();
    own_server_answers(&mut model, instance);
    let (attempt, prompt_id, _) = preparing(&mut model);
    lose_own_server(&mut model);

    let applied = own_server_answers(&mut model, instance);

    assert_eq!(applied.transition, ClientTransition::Continue);
    assert!(model.awaits_preparation(attempt, prompt_id));
}

#[test]
fn a_preparation_whose_answer_a_run_lost_is_asked_again_of_the_next_run() {
    let mut model = model();
    let instance = SessionId::new();
    own_server_answers(&mut model, instance);
    let (_, prompt_id, request) = preparing(&mut model);

    model.note_own_server_lost();
    own_lifecycle(&mut model, ManagedEvent::Connecting);
    let applied = own_server_answers(&mut model, instance);

    let (_, asked_for, asked) = asked_again(&applied).expect("the preparation is asked again");
    assert_eq!(asked_for, prompt_id);
    assert_eq!(asked, request);
}

#[test]
fn a_preparation_its_server_refuses_refuses_the_claim() {
    let mut model = model();
    own_server_answers(&mut model, SessionId::new());
    let (attempt, prompt_id, _) = preparing(&mut model);

    let failed = failing(
        &mut model,
        attempt,
        prompt_id,
        PreparationFailure::other("The directory is not a Repository"),
    );

    assert!(failed.answered);
    assert!(
        model.provisional().is_some_and(ProvisionalSession::refused),
        "refused as any failure is, for Return to ask again"
    );
}

/// A preparation cut off with this machine's Server may fail before the
/// Client hears that Server go, the managed client reading a build before
/// it says so: it is held all the same, and asked again as a Server
/// answers.
#[test]
fn a_preparation_cut_off_before_its_server_is_heard_to_go_is_asked_again() {
    let mut model = model();
    let instance = SessionId::new();
    own_server_answers(&mut model, instance);
    let (first, prompt_id, request) = preparing(&mut model);

    let failed = fail(&mut model, first, prompt_id);
    assert!(failed.released.is_none());
    assert!(
        model.provisional().is_some_and(|claim| !claim.refused()),
        "held, not refused"
    );
    lose_own_server(&mut model);
    let applied = own_server_answers(&mut model, instance);

    let (attempt, asked_for, asked) =
        asked_again(&applied).expect("the preparation is asked again");
    assert_ne!(attempt, first);
    assert_eq!(asked_for, prompt_id);
    assert_eq!(asked, request);
}

/// A model whose Landing stands on `studio`, which answers, its own Server having
/// answered once as `instance`.
fn turned_to_studio(instance: SessionId) -> ClientModel {
    let mut model = model();
    own_server_answers(&mut model, instance);
    catalog(&mut model, &studio(), ManagedEvent::RemoteRecovered);
    act(&mut model, ReaderAct::MoveLanding(studio()));
    model
}

/// A Remote's preparation goes through this machine's own Server, so its
/// replacement cuts it off too: it is asked again of the Remote, which kept
/// it, once this machine's Server answers.
#[test]
fn a_remotes_preparation_cut_off_by_this_machines_replacement_is_asked_again() {
    let mut model = turned_to_studio(SessionId::new());
    let (first, prompt_id, request) = preparing(&mut model);

    lose_own_server(&mut model);
    let failed = fail(&mut model, first, prompt_id);
    assert!(failed.released.is_none(), "held, not refused");
    assert!(model.provisional().is_some());
    let applied = own_server_answers(&mut model, SessionId::new());

    let (attempt, asked_for, asked) =
        asked_again(&applied).expect("the preparation is asked again");
    assert_ne!(attempt, first);
    assert_eq!(asked_for, prompt_id);
    assert_eq!(asked, request);
    assert_eq!(
        model.landing_origin(),
        &studio(),
        "of the Remote it was asked of"
    );
}

#[test]
fn a_remotes_preparation_in_flight_at_this_machines_replacement_is_asked_again() {
    let mut model = turned_to_studio(SessionId::new());
    let (_, prompt_id, request) = preparing(&mut model);

    let applied = replace_own_server(&mut model);

    let (_, asked_for, asked) = asked_again(&applied).expect("the preparation is asked again");
    assert_eq!(asked_for, prompt_id);
    assert_eq!(asked, request);
}

#[test]
fn a_replaced_server_takes_down_an_interrupt_armed_in_the_open_session() {
    let mut model = reading(&kept_going_by_a_subagent(), SessionId::new());
    act(&mut model, ReaderAct::RequestInterrupt(moment()));
    assert_eq!(
        model.composer_mode(),
        ComposerMode::InterruptConfirmation {
            turn_id: None,
            armed_at: crate::fixtures::start()
        },
        "the Subagents the snapshot shows are the model's own to read"
    );

    lose_own_server(&mut model);
    apply(
        &mut model,
        ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Connected(crate::fixtures::health(
                SessionId::new(),
            ))),
            moment: crate::fixtures::start(),
        },
    );

    assert!(model.open().route().is_some(), "the Session stays open");
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn the_leader_stands_across_a_replaced_server() {
    let mut model = reading(&snapshot(), SessionId::new());
    act(&mut model, ReaderAct::BeginLeader);

    replace_own_server(&mut model);

    assert_eq!(model.composer_mode(), ComposerMode::Leader);
}

#[test]
fn an_unasked_replacement_asks_reattach_and_raises_the_restart_notice_while_an_asked_one_does_not()
{
    let session = snapshot();
    let mut model = reading(&session, SessionId::new());
    let reference = model.on_landing_origin(session.session.id);

    let applied = replace_own_server(&mut model);
    assert_eq!(applied.reattach, Some(reference.clone()));
    assert_eq!(
        model.notices().showing().map(|n| n.text.as_str()),
        Some(crate::notice::SERVER_RESTARTED)
    );

    // Dismissing and then asking for a replacement raises no restart notice.
    let id = model.notices().showing().unwrap().identity.clone();
    model.notices_mut().dismiss(&id);
    assert!(model.notices().showing().is_none());

    model.note_new_instance_asked();
    let asked = replace_own_server(&mut model);
    assert_eq!(asked.reattach, Some(reference));
    assert!(model.notices().showing().is_none());
}

#[test]
fn local_onboarded_tracks_health_and_is_monotonic_within_a_connection() {
    let mut model = model();
    assert_eq!(model.local_onboarded(), None);

    own_server_answers(&mut model, SessionId::new());
    assert_eq!(model.local_onboarded(), Some(false));

    apply(
        &mut model,
        ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Onboarded(true)),
            moment: moment(),
        },
    );
    assert_eq!(model.local_onboarded(), Some(true));

    // Within the same connection, a late Onboarded(false) does not revert true.
    apply(
        &mut model,
        ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Onboarded(false)),
            moment: moment(),
        },
    );
    assert_eq!(model.local_onboarded(), Some(true));

    // A fresh Server connection can report false again.
    own_server_answers(&mut model, SessionId::new());
    assert_eq!(model.local_onboarded(), Some(false));
}

/// How this machine's own Server's identity key stands is held as its lifecycle
/// stream last said, wherever the Landing stands, and is none before it has
/// said.
#[test]
fn the_own_servers_identity_standing_is_held_as_last_told() {
    let mut model = model();
    assert_eq!(model.identity_standing(), None);
    let standing = shaman_protocol::IdentityStanding {
        review: Some([1; 32]),
        backing: shaman_protocol::IdentityBacking::Software {
            tier: shaman_protocol::SoftwareFallbackTier::File,
            fingerprint: "sha256:aa".to_owned(),
            hardware_available: true,
            notice_dismissed: false,
        },
        allow_software: None,
        release_build: true,
        blast_radius: shaman_protocol::IdentityBlastRadius {
            peers: 1,
            remotes: 2,
            relay_logins: 3,
        },
        startup_serving_blocked: None,
        runtime_permanent_failure: None,
        record: None,
        upgrade_offer: None,
        software_consent: None,
    };
    apply(
        &mut model,
        ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::IdentityStanding(standing.clone())),
            moment: moment(),
        },
    );
    assert_eq!(model.identity_standing(), Some(&standing));

    let reset = shaman_protocol::IdentityStanding {
        review: Some([1; 32]),
        backing: shaman_protocol::IdentityBacking::None,
        blast_radius: shaman_protocol::IdentityBlastRadius::default(),
        ..standing
    };
    apply(
        &mut model,
        ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::IdentityStanding(reset.clone())),
            moment: moment(),
        },
    );
    assert_eq!(model.identity_standing(), Some(&reset));
}

#[test]
fn a_remote_session_update_skipping_an_unknown_change_raises_the_newer_remote_notice() {
    let mut model = turned_to_studio(SessionId::new());
    let session = snapshot();
    let reference = model.on_landing_origin(session.session.id);
    act(
        &mut model,
        ReaderAct::OpenSession(reference, crate::fixtures::moment()),
    );
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session.clone()),
            moment: moment(),
        },
    );
    assert!(model.notices().showing().is_none());

    // An update from the Remote containing an unknown change raises NewerRemote
    // even if the update is stale and does not land.
    let update = shaman_protocol::SessionUpdate {
        session_id: session.session.id,
        revision: session.revision,
        changes: vec![shaman_protocol::SessionChange::Unknown],
    };
    apply(
        &mut model,
        ClientEvent::Session {
            event: crate::events::SessionEvent::Updated(update),
            moment: moment(),
        },
    );
    let notice = model
        .notices()
        .showing()
        .expect("NewerRemote notice raised");
    assert_eq!(
        notice.kind,
        crate::notice::NoticeKind::NewerRemote("studio".to_owned())
    );
    assert_eq!(
        notice.text,
        "studio runs a newer Shaman; some things may not show."
    );
}
