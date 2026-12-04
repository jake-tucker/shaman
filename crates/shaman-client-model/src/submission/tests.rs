//! What a reader asks of a Session from its composer, through the model's
//! entrance with no Server and no runtime: drafts written and submitted, the
//! Server's answers and the Session's stream in, and what the model asks and
//! reads afterward out.

use shaman_protocol::{
    CreateSessionRequest, ExecutionDirectory, ExecutionDirectoryStatus, InitialPrompt,
    PromptDelivery, PromptId, PromptStatus, PromptWithdrawal, SessionErrorCode, SessionId, TurnId,
    Workspace,
};

use super::*;
use crate::{
    client::ClientModel,
    draft::DraftKey,
    entrance::{Applied, ClientEvent, ClientTransition, ReaderAct, SubmissionOutcome},
    fixtures::{
        act, apply, holding, land, landing, model, moment, open_on, root, settling, snapshot,
        submit, submit_preparing, write,
    },
};

fn created(applied: Applied) -> CreateSessionRequest {
    match applied.transition {
        ClientTransition::CreateSession { request, .. } => request,
        other => panic!("expected a creation, got {other:?}"),
    }
}

fn admitted(applied: Applied) -> InitialPrompt {
    match applied.transition {
        ClientTransition::AdmitPrompt { request, .. } => request.prompt,
        other => panic!("expected an admission, got {other:?}"),
    }
}

fn refuse_creation(
    model: &mut ClientModel,
    prompt: &InitialPrompt,
    code: Option<SessionErrorCode>,
) -> Applied {
    let attempt = model
        .current_creation_attempt()
        .unwrap_or_else(|| crate::submission::CreationAttempt::from_count(0));
    apply(
        model,
        ClientEvent::SessionCreationFailed {
            attempt,
            prompt_id: prompt.id,
            code,
            error: "no room".to_owned(),
        },
    )
}

fn interrupt(model: &mut ClientModel) -> Applied {
    let moment = moment();
    act(model, ReaderAct::RequestInterrupt(moment));
    act(model, ReaderAct::ConfirmInterrupt(moment))
}

#[test]
fn a_landing_prompt_claims_a_provisional_session_and_asks_for_it_where_the_landing_stands() {
    let mut model = model();
    write(&mut model, "Fix the bug");
    let generation = model.transcript_generation();

    let request = created(submit(&mut model, PromptDelivery::Steer));

    assert_eq!(request.prompt.text, "Fix the bug");
    assert_eq!(request.execution_directory.path, root());
    let claim = model.provisional().expect("the claim stands");
    assert_eq!(claim.prompt().id, request.prompt.id);
    assert_eq!(claim.phase(), ProvisionalSessionPhase::CreatingSession);
    assert!(model.drafts().is_empty(&DraftKey::Landing));
    assert_ne!(
        model.transcript_generation(),
        generation,
        "the claim is drawn afresh"
    );
    let drawn = model
        .provisional_snapshot(&Workspace::directory(root().to_path_buf()), None)
        .expect("the claim draws a Session");
    assert_eq!(drawn.title, "Fix the bug");
    assert_eq!(drawn.session.id, claim.session_id());
}

#[test]
fn the_created_session_lets_the_claim_go_before_it_is_taken_and_inherits_the_draft() {
    let mut model = model();
    write(&mut model, "Begin");
    let request = created(submit(&mut model, PromptDelivery::Steer));
    // Typed while the claim waits, kept under the Landing's own composer.
    write(&mut model, "and then");
    let claim = model.provisional_reference().expect("the claim stands");
    model.hold_view(claim.clone());
    let made = holding(
        &snapshot(),
        &request.prompt,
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

    assert!(applied.released.is_some());
    assert!(
        model.view(&claim).is_none(),
        "nothing keyed by the claim outlives it"
    );
    let session = DraftKey::Session(model.in_outlook(made.session.id));
    assert_eq!(model.drafts().text(&session), "and then");
    assert!(!model.submission_pending());
}

#[test]
fn a_snapshot_says_beforehand_that_it_lets_the_claim_go_and_no_longer_once_it_has() {
    let mut model = model();
    write(&mut model, "Begin");
    submit(&mut model, PromptDelivery::Steer);
    let claim = model.provisional_reference().expect("the claim stands");
    model.hold_view(claim.clone());
    let session = snapshot();
    let event = crate::events::SessionEvent::snapshot(session.clone());

    // Only beforehand can a Client learn it, while the Landing is still the
    // one in view: once the snapshot is taken there is no claim to answer for.
    assert!(model.session_event_releases_claim(&event));
    let taken = model.take_landing(event.clone()).expect("a snapshot lands");
    assert!(!model.session_event_releases_claim(&event));
    model.settle_landing(&taken, moment());

    assert!(model.provisional().is_none());
    assert!(
        model.view(&claim).is_none(),
        "the claim's view went with it"
    );
    let opened = model.in_outlook(session.session.id);
    assert_eq!(model.open().reference(), Some(&opened));
    assert!(
        model.view(&opened).is_some(),
        "the Session landed in its place"
    );
}

#[test]
fn a_snapshot_passed_over_while_events_are_blocked_leaves_the_claim_standing() {
    // Leaving a Session for the Landing passes over what its stream still
    // sends, and a claim made there is answered by none of it.
    let left = snapshot();
    let mut model = open_on(&left);
    crate::fixtures::open_landing(&mut model);
    write(&mut model, "Begin");
    submit(&mut model, PromptDelivery::Steer);
    let event = crate::events::SessionEvent::snapshot(left.clone());

    assert!(!model.session_event_releases_claim(&event));
    land(&mut model, &left);

    assert!(model.provisional().is_some());
    assert!(model.open().route().is_none());
}

#[test]
fn a_refused_creation_keeps_the_claim_and_an_empty_submit_asks_for_the_same_prompt_again() {
    let mut model = model();
    write(&mut model, "Begin");
    let first = created(submit(&mut model, PromptDelivery::Steer));

    let refused = refuse_creation(&mut model, &first.prompt, None);
    assert!(refused.answered);
    assert!(refused.released.is_none());
    assert_eq!(
        model.provisional().map(ProvisionalSession::state),
        Some(&ClaimState::Refused {
            error: "no room".to_owned()
        })
    );

    let retried = submit(&mut model, PromptDelivery::Steer);
    assert_eq!(
        retried.submitted,
        Some(SubmissionOutcome::Claimed { retried: true })
    );
    assert_eq!(created(retried).prompt.id, first.prompt.id);
    assert!(!model.provisional().expect("claimed again").refused());
}

#[test]
fn a_refusal_of_a_creation_not_awaited_answers_nothing() {
    let mut model = model();
    let stray = InitialPrompt {
        id: PromptId::new(),
        text: "stray".to_owned(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
    };

    let refused = refuse_creation(&mut model, &stray, None);

    assert!(!refused.answered);
    assert_eq!(model.composer_line(), None);
}

#[test]
fn a_refused_skill_invocation_gives_the_prompt_back_to_an_empty_landing_draft() {
    let mut model = model();
    write(&mut model, "Begin");
    let first = created(submit(&mut model, PromptDelivery::Steer));

    refuse_creation(
        &mut model,
        &first.prompt,
        Some(SessionErrorCode::InvalidSkillInvocation),
    );

    assert_eq!(model.drafts().text(&DraftKey::Landing), "Begin");
}

#[test]
fn leaving_a_refused_claim_keeps_its_prompt_as_the_landings_draft() {
    let mut model = model();
    write(&mut model, "Begin");
    let first = created(submit(&mut model, PromptDelivery::Steer));
    refuse_creation(&mut model, &first.prompt, None);

    let applied = crate::fixtures::open_landing(&mut model);

    assert!(applied.released.is_some());
    assert_eq!(model.drafts().text(&DraftKey::Landing), "Begin");
}

#[test]
fn opening_a_session_gives_up_the_claim_so_a_claim_and_a_route_never_stand_together() {
    let mut model = model();
    write(&mut model, "Begin");
    submit(&mut model, PromptDelivery::Steer);
    let elsewhere = model.in_outlook(SessionId::new());

    let applied = act(
        &mut model,
        ReaderAct::OpenSession(elsewhere.clone(), crate::fixtures::moment()),
    );

    assert!(applied.released.is_some());
    assert!(model.provisional().is_none());
    assert_eq!(model.open().route(), Some(&elsewhere));
}

#[test]
fn a_creation_refused_after_the_reader_left_is_said_on_the_landing_they_return_to() {
    let mut model = model();
    write(&mut model, "Begin");
    let first = created(submit(&mut model, PromptDelivery::Steer));
    let elsewhere = model.in_outlook(SessionId::new());
    act(
        &mut model,
        ReaderAct::OpenSession(elsewhere, crate::fixtures::moment()),
    );

    refuse_creation(&mut model, &first.prompt, None);
    assert_eq!(model.composer_line(), None, "said nowhere but the Landing");

    let left = crate::fixtures::open_landing(&mut model);
    assert!(left.left);
    assert_eq!(model.composer_line(), Some("no room"));
    assert_eq!(model.drafts().text(&DraftKey::Landing), "Begin");
}

#[test]
fn a_creation_answered_after_the_reader_left_settles_its_draft_and_opens_nothing() {
    let mut model = model();
    write(&mut model, "Begin");
    let first = created(submit(&mut model, PromptDelivery::Steer));
    crate::fixtures::open_landing(&mut model);
    let made = holding(
        &snapshot(),
        &first.prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );

    let applied = apply(
        &mut model,
        ClientEvent::SessionCreated {
            snapshot: Box::new(made),
            moment: moment(),
        },
    );

    assert!(
        applied.detached,
        "the entrance says it was walked away from"
    );
    assert!(model.open().route().is_none());
    assert!(!model.submission_pending());
}

#[test]
fn a_creation_answering_another_claim_leaves_the_claim_standing() {
    let mut model = model();
    write(&mut model, "Begin");
    submit(&mut model, PromptDelivery::Steer);

    let applied = apply(
        &mut model,
        ClientEvent::SessionCreated {
            snapshot: Box::new(snapshot()),
            moment: moment(),
        },
    );

    assert!(!applied.detached);
    assert!(applied.released.is_none());
    assert!(model.provisional().is_some());
}

#[test]
fn a_landing_that_names_nowhere_to_work_refuses_the_prompt_and_keeps_the_draft() {
    let mut model = model();
    write(&mut model, "Begin");

    let applied = act(
        &mut model,
        ReaderAct::Submit {
            delivery: PromptDelivery::Steer,
            landing: LandingPlace {
                execution_directory: None,
                ..landing()
            },
        },
    );

    assert_eq!(applied.submitted, Some(SubmissionOutcome::Nothing));
    assert_eq!(
        model.composer_line(),
        Some("Choose a working copy before starting a session")
    );
    assert_eq!(model.drafts().text(&DraftKey::Landing), "Begin");
    assert!(model.provisional().is_none());
}

#[test]
fn a_landing_still_resolving_or_unavailable_holds_the_draft_and_says_why() {
    let mut model = model();
    write(&mut model, "Begin");

    act(
        &mut model,
        ReaderAct::Submit {
            delivery: PromptDelivery::Steer,
            landing: LandingPlace {
                resolving: Some("shaman".to_owned()),
                ..landing()
            },
        },
    );
    assert_eq!(
        model.composer_line(),
        Some("shaman is still resolving; this waits until its server answers")
    );

    act(
        &mut model,
        ReaderAct::Submit {
            delivery: PromptDelivery::Steer,
            landing: LandingPlace {
                execution_status: ExecutionDirectoryStatus::Unavailable {
                    reason: "gone".to_owned(),
                },
                ..landing()
            },
        },
    );
    assert_eq!(
        model.composer_line(),
        Some("Execution directory unavailable: gone")
    );
    assert_eq!(model.drafts().text(&DraftKey::Landing), "Begin");
}

#[test]
fn a_blank_draft_is_refused_with_words_saying_why() {
    let mut model = open_on(&snapshot());
    write(&mut model, "   ");

    assert_eq!(
        submit(&mut model, PromptDelivery::Steer).submitted,
        Some(SubmissionOutcome::Nothing)
    );
    assert_eq!(
        model.composer_line(),
        Some("Prompt must contain non-whitespace text")
    );
}

#[test]
fn a_new_worktree_is_prepared_first_and_the_session_asked_for_in_it() {
    let mut model = model();
    write(&mut model, "Begin");
    let ClientTransition::PrepareCheckout {
        attempt,
        prompt_id,
        request,
    } = submit_preparing(&mut model).transition
    else {
        panic!("a new Worktree is prepared first");
    };
    assert_eq!(request.prompt.text, "Begin");
    assert_eq!(
        model.provisional().map(ProvisionalSession::phase),
        Some(ProvisionalSessionPhase::PreparingWorktree)
    );
    assert!(model.awaits_preparation(attempt, prompt_id));
    assert!(!model.awaits_preparation(PreparationAttempt::from_count(0), prompt_id));

    let destination = ExecutionDirectory {
        path: root().join("worktree"),
    };
    let create = created(apply(
        &mut model,
        ClientEvent::CheckoutPrepared {
            attempt,
            prompt_id,
            prepared: Prepared {
                id: request.id,
                destination: destination.clone(),
                ready: true,
            },
            error: None,
        },
    ));
    assert_eq!(create.preparation_id, Some(request.id));
    assert_eq!(create.execution_directory, destination);
    assert_eq!(
        model.provisional().map(ProvisionalSession::phase),
        Some(ProvisionalSessionPhase::CreatingSession)
    );
    assert!(model.intent_already_prepared(Some(&destination.path)));
}

#[test]
fn a_failed_preparation_refuses_the_claim_and_a_stale_attempt_answers_nothing() {
    let mut model = model();
    write(&mut model, "Begin");
    let ClientTransition::PrepareCheckout {
        attempt, prompt_id, ..
    } = submit_preparing(&mut model).transition
    else {
        panic!("a new Worktree is prepared first");
    };

    let stale = apply(
        &mut model,
        ClientEvent::CheckoutPreparationFailed {
            attempt: PreparationAttempt::from_count(0),
            prompt_id,
            failure: crate::submission::PreparationFailure::other("stale"),
        },
    );
    assert!(!stale.answered);
    assert!(!model.provisional().expect("the claim stands").refused());

    let failed = apply(
        &mut model,
        ClientEvent::CheckoutPreparationFailed {
            attempt,
            prompt_id,
            failure: crate::submission::PreparationFailure::other("no git"),
        },
    );
    assert!(failed.answered);
    assert!(model.provisional().expect("the claim stands").refused());
}

#[test]
fn an_interrupt_while_the_worktree_is_prepared_gives_the_prompt_back_to_the_landing() {
    let mut model = model();
    write(&mut model, "Begin");
    submit_preparing(&mut model);

    let applied = interrupt(&mut model);

    assert!(applied.released.is_some());
    assert!(model.provisional().is_none());
    assert!(!model.submission_pending());
    assert_eq!(model.drafts().text(&DraftKey::Landing), "Begin");
}

#[test]
fn leaving_a_worktree_intent_behind_gives_its_prompt_back() {
    let mut model = model();
    write(&mut model, "Begin");
    submit_preparing(&mut model);

    let applied = act(&mut model, ReaderAct::LeaveWorktreeIntent);

    assert!(applied.released.is_some());
    assert!(!model.submission_pending());
    assert_eq!(
        model.composer_line(),
        Some("Worktree preparation left in its previous context; draft retained")
    );
    assert_eq!(model.drafts().text(&DraftKey::Landing), "Begin");
}

#[test]
fn a_steer_is_drawn_from_this_clients_hand_until_its_session_delivers_it() {
    let session = snapshot();
    let mut model = open_on(&session);
    write(&mut model, "Look here");
    let steer = admitted(submit(&mut model, PromptDelivery::Steer));
    assert_eq!(
        model
            .pending_prompts(session.session.id)
            .iter()
            .map(|pending| pending.prompt.id)
            .collect::<Vec<_>>(),
        vec![steer.id],
        "drawn before the Server has said anything"
    );

    // Admitted, it is still the Prompt on its way until the Session itself
    // reports it, and it is drawn once either way.
    let reference = model.in_outlook(session.session.id);
    apply(
        &mut model,
        ClientEvent::PromptAdmitted {
            session: reference,
            prompt_id: steer.id,
        },
    );
    assert!(model.submission_pending());
    let waiting = holding(
        &session,
        &steer,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    land(&mut model, &waiting);
    assert!(!model.submission_pending());
    assert_eq!(model.pending_prompts(session.session.id).len(), 1);

    land(&mut model, &settling(&waiting, 0, PromptStatus::Delivered));
    assert!(model.pending_prompts(session.session.id).is_empty());
}

#[test]
fn a_steer_admitted_after_the_reader_left_is_followed_there() {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    write(&mut model, "Look here");
    let steer = admitted(submit(&mut model, PromptDelivery::Steer));
    crate::fixtures::open_landing(&mut model);

    apply(
        &mut model,
        ClientEvent::PromptAdmitted {
            session: reference,
            prompt_id: steer.id,
        },
    );

    assert!(!model.submission_pending());
    assert_eq!(
        model
            .pending_prompts(session.session.id)
            .iter()
            .map(|pending| pending.prompt.id)
            .collect::<Vec<_>>(),
        vec![steer.id],
        "followed for when the reader comes back"
    );
}

#[test]
fn a_steer_first_seen_already_withdrawn_behind_a_compaction_comes_back_in_the_same_landing() {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    write(&mut model, "After the compaction");
    let steer = admitted(submit(&mut model, PromptDelivery::Steer));
    let mut withdrawn = holding(
        &session,
        &steer,
        PromptDelivery::Steer,
        PromptStatus::Cancelled,
    );
    withdrawn.prompts[0].withdrawal = Some(PromptWithdrawal::CompactionUnfinished {
        turn_id: TurnId::new(),
    });

    land(&mut model, &withdrawn);

    assert!(!model.submission_pending());
    assert_eq!(
        model.drafts().text(&DraftKey::Session(reference)),
        "After the compaction"
    );
    assert!(model.pending_prompts(session.session.id).is_empty());
}

#[test]
fn a_queued_prompt_is_listed_while_it_is_on_its_way_and_once_admitted() {
    let session = snapshot();
    let mut model = open_on(&session);
    write(&mut model, "Later");

    let queued = admitted(submit(&mut model, PromptDelivery::Queue));

    let listed = model.queued_prompts(session.session.id);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, queued.id);
    assert_eq!(listed[0].text, "Later");
    land(
        &mut model,
        &holding(
            &session,
            &queued,
            PromptDelivery::Queue,
            PromptStatus::Pending,
        ),
    );
    assert_eq!(model.queued_prompts(session.session.id).len(), 1);
}

#[test]
fn a_refused_admission_restores_the_draft_and_one_found_admitted_after_all_empties_it() {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    write(&mut model, "Try this");
    let prompt = admitted(submit(&mut model, PromptDelivery::Steer));

    let refused = apply(
        &mut model,
        ClientEvent::PromptAdmissionFailed {
            session: reference.clone(),
            prompt_id: prompt.id,
            error: "busy".to_owned(),
        },
    );
    assert!(refused.answered);
    let key = DraftKey::Session(reference);
    assert_eq!(model.drafts().text(&key), "Try this");
    assert_eq!(model.composer_line(), Some("busy"));

    land(
        &mut model,
        &holding(
            &session,
            &prompt,
            PromptDelivery::Steer,
            PromptStatus::Pending,
        ),
    );
    assert!(model.drafts().is_empty(&key));
    assert_eq!(model.composer_line(), None);
}

#[test]
fn a_prompt_an_interrupt_withdraws_comes_back_to_the_draft_it_was_written_in() {
    let mut session = snapshot();
    session.session.working_since = Some(shaman_protocol::SessionTimestamp(1));
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    write(&mut model, "Go");
    let prompt = admitted(submit(&mut model, PromptDelivery::Steer));
    let waiting = holding(
        &session,
        &prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    land(&mut model, &waiting);

    interrupt(&mut model);
    land(&mut model, &settling(&waiting, 0, PromptStatus::Cancelled));

    assert_eq!(model.drafts().text(&DraftKey::Session(reference)), "Go");
}

#[test]
fn a_withdrawal_owed_is_forgotten_once_the_reader_leaves_the_session() {
    let mut session = snapshot();
    session.session.working_since = Some(shaman_protocol::SessionTimestamp(1));
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    write(&mut model, "Go");
    let prompt = admitted(submit(&mut model, PromptDelivery::Steer));
    let waiting = holding(
        &session,
        &prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    land(&mut model, &waiting);
    interrupt(&mut model);

    act(
        &mut model,
        ReaderAct::OpenSession(reference.clone(), crate::fixtures::moment()),
    );
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(settling(&waiting, 0, PromptStatus::Cancelled)),
            moment: moment(),
        },
    );

    assert!(
        model.drafts().is_empty(&DraftKey::Session(reference)),
        "the answer is stale once the reader has left"
    );
}

#[test]
fn a_prompt_withdrawn_while_the_reader_writes_again_waits_in_the_composers_history() {
    let mut session = snapshot();
    session.session.working_since = Some(shaman_protocol::SessionTimestamp(1));
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    write(&mut model, "Go");
    let prompt = admitted(submit(&mut model, PromptDelivery::Steer));
    let waiting = holding(
        &session,
        &prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    land(&mut model, &waiting);
    interrupt(&mut model);
    write(&mut model, "Something else");

    land(&mut model, &settling(&waiting, 0, PromptStatus::Cancelled));

    let key = DraftKey::Session(reference);
    assert_eq!(model.drafts().text(&key), "Something else");
    let draft = model.drafts_mut().draft_mut(key);
    draft.recall_previous().expect("the history holds it");
    assert_eq!(draft.text(), "Go");
}

#[test]
fn a_subagents_session_refuses_a_prompt() {
    let mut session = snapshot();
    session.session.parent = Some(SessionId::new());
    let mut model = open_on(&session);
    write(&mut model, "Hello");

    assert_eq!(
        submit(&mut model, PromptDelivery::Steer).submitted,
        Some(SubmissionOutcome::Nothing)
    );
    assert!(!model.submission_pending());
}

#[test]
fn a_peer_owned_subagents_session_refuses_a_prompt() {
    let mut session = snapshot();
    let parent = SessionId::new();
    session.session.remote_parent = Some(shaman_protocol::RemoteParent {
        peer_fingerprint: "laptop-key".to_owned(),
        peer_name: "laptop".to_owned(),
        parent_session_id: parent,
        root_session_id: parent,
        delegator_name: None,
        ancestor_depth: 1,
        origin_max_depth: 3,
        origin_max_concurrent: 4,
    });
    let mut model = open_on(&session);
    write(&mut model, "Hello");

    assert_eq!(
        submit(&mut model, PromptDelivery::Steer).submitted,
        Some(SubmissionOutcome::Nothing)
    );
    assert!(!model.submission_pending());
}
