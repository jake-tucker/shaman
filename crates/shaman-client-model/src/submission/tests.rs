//! What a reader asks of a Session from its composer, with no Server and no
//! runtime: drafts written and submitted, the Server's answers and the
//! Session's stream in, and what the model asks and reads afterward out.

use shaman_protocol::{
    ExecutionDirectoryStatus, InitialPrompt, Prompt, PromptDelivery, PromptOrder, PromptStatus,
    PromptWithdrawal, SessionErrorCode, SessionRevision, SessionSnapshot, TurnId, Workspace,
};

use super::*;
use crate::{
    draft::DraftKey,
    events::SessionEvent,
    fixtures::{root, snapshot},
};

fn model() -> ClientModel {
    ClientModel::new(Workspace::directory(root().to_path_buf()))
}

fn landing() -> LandingStand {
    LandingStand {
        execution_directory: Some(root().to_path_buf()),
        execution_status: ExecutionDirectoryStatus::Available,
        new_worktree: None,
        resolving: None,
        agent_selection: None,
    }
}

fn write(model: &mut ClientModel, text: &str) {
    let key = model.draft_in_view();
    let draft = model.drafts_mut().draft_mut(key);
    let end = draft.text().len();
    draft.replace(end..end, text).expect("the end is a span");
}

/// A model whose main view has `session` open and hydrated.
fn open_on(session: &SessionSnapshot) -> ClientModel {
    let mut model = model();
    model.open_route(model.in_outlook(session.session.id));
    model.unblock_session_events();
    land(&mut model, session.clone());
    model
}

/// Lands `session` on the open Session as its stream would, and settles what
/// this Client asked of it.
fn land(model: &mut ClientModel, session: SessionSnapshot) {
    let taken = model
        .take_session_event(SessionEvent::snapshot(session))
        .expect("a snapshot lands");
    model.reconcile_submissions(&taken);
}

/// `session` again, a revision on, holding `prompt` as `status`.
fn holding(
    session: &SessionSnapshot,
    prompt: &InitialPrompt,
    delivery: PromptDelivery,
    status: PromptStatus,
) -> SessionSnapshot {
    let mut next = session.clone();
    next.revision = SessionRevision(session.revision.0 + 1);
    next.prompts.push(Prompt {
        id: prompt.id,
        text: prompt.text.clone(),
        skill_invocations: prompt.skill_invocations.clone(),
        attachments: prompt.attachments.clone(),
        delivery,
        admission_order: PromptOrder(next.prompts.len() as u64 + 1),
        status,
        withdrawal: None,
        author: None,
        taken: None,
    });
    next
}

fn admitted(submitted: Submitted) -> InitialPrompt {
    match submitted {
        Submitted::Admit { request, .. } => request.prompt,
        other => panic!("expected an admission, got {other:?}"),
    }
}

fn created(submitted: Submitted) -> CreateSessionRequest {
    match submitted {
        Submitted::Claimed {
            creation: Creation::CreateSession(request),
            ..
        } => request,
        other => panic!("expected a creation, got {other:?}"),
    }
}

#[test]
fn a_landing_prompt_claims_a_provisional_session_and_asks_for_it_where_the_landing_stands() {
    let mut model = model();
    write(&mut model, "Fix the bug");

    let request = created(model.submit(PromptDelivery::Steer, &landing()));

    assert_eq!(request.prompt.text, "Fix the bug");
    assert_eq!(request.execution_directory.path, root());
    let claim = model.provisional().expect("the claim stands");
    assert_eq!(claim.prompt().id, request.prompt.id);
    assert_eq!(claim.phase(), ProvisionalSessionPhase::CreatingSession);
    assert!(model.drafts().is_empty(&DraftKey::Landing));
    let drawn = model
        .provisional_snapshot(&Workspace::directory(root().to_path_buf()), None, None)
        .expect("the claim draws a Session");
    assert_eq!(drawn.title, "Fix the bug");
    assert_eq!(drawn.session.id, claim.session_id());
}

#[test]
fn the_created_session_lets_the_claim_go_before_it_is_taken_and_inherits_the_draft() {
    let mut model = model();
    write(&mut model, "Begin");
    let request = created(model.submit(PromptDelivery::Steer, &landing()));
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

    assert!(matches!(
        model.take_created_session(&made),
        CreationTaken::Open { released: Some(_) }
    ));
    assert!(
        model.view(&claim).is_none(),
        "nothing keyed by the claim outlives it"
    );
    model.unblock_session_events();
    land(&mut model, made.clone());

    let session = DraftKey::Session(model.in_outlook(made.session.id));
    assert_eq!(model.drafts().text(&session), "and then");
    assert!(!model.submission_pending());
}

#[test]
fn a_snapshot_arriving_says_beforehand_that_it_lets_the_claim_go_and_then_does() {
    let mut model = model();
    write(&mut model, "Begin");
    model.submit(PromptDelivery::Steer, &landing());
    let session = snapshot();
    let event = SessionEvent::snapshot(session.clone());

    assert!(model.session_event_releases_claim(&event));
    model.take_session_event(event).expect("a snapshot lands");

    assert!(model.provisional().is_none());
    assert_eq!(
        model.open().reference(),
        Some(&model.in_outlook(session.session.id))
    );
}

#[test]
fn a_refused_creation_keeps_the_claim_and_an_empty_submit_asks_for_the_same_prompt_again() {
    let mut model = model();
    write(&mut model, "Begin");
    let first = created(model.submit(PromptDelivery::Steer, &landing()));

    let refusal = model
        .take_creation_failure(first.prompt.id, None, "no room".to_owned())
        .expect("the refusal answers the Prompt on its way");
    assert!(refusal.released.is_none());
    let claim = model.provisional().expect("the claim stands refused");
    assert_eq!(
        claim.standing(),
        &ClaimStanding::Refused {
            error: "no room".to_owned()
        }
    );

    let retried = model.submit(PromptDelivery::Steer, &landing());
    assert!(matches!(retried, Submitted::Claimed { retried: true, .. }));
    assert_eq!(created(retried).prompt.id, first.prompt.id);
    assert!(!model.provisional().expect("claimed again").refused());
}

#[test]
fn a_refused_skill_invocation_gives_the_prompt_back_to_an_empty_landing_draft() {
    let mut model = model();
    write(&mut model, "Begin");
    let first = created(model.submit(PromptDelivery::Steer, &landing()));

    model.take_creation_failure(
        first.prompt.id,
        Some(SessionErrorCode::InvalidSkillInvocation),
        "no such skill".to_owned(),
    );

    assert_eq!(model.drafts().text(&DraftKey::Landing), "Begin");
}

#[test]
fn leaving_a_refused_claim_keeps_its_prompt_as_the_landings_draft() {
    let mut model = model();
    write(&mut model, "Begin");
    let first = created(model.submit(PromptDelivery::Steer, &landing()));
    model.take_creation_failure(first.prompt.id, None, "no room".to_owned());

    assert!(model.abandon_provisional_session().is_some());

    assert_eq!(model.drafts().text(&DraftKey::Landing), "Begin");
}

#[test]
fn a_creation_refused_after_the_reader_left_is_said_on_the_landing_they_return_to() {
    let mut model = model();
    write(&mut model, "Begin");
    let first = created(model.submit(PromptDelivery::Steer, &landing()));
    model.abandon_provisional_session();
    let elsewhere = snapshot();
    model.open_route(model.in_outlook(elsewhere.session.id));

    model.take_creation_failure(first.prompt.id, None, "no room".to_owned());
    assert_eq!(model.composer_line(), None, "said nowhere but the Landing");

    model.leave_route();
    model.deliver_deferred_refusal();
    assert_eq!(model.composer_line(), Some("no room"));
    assert_eq!(model.drafts().text(&DraftKey::Landing), "Begin");
}

#[test]
fn a_creation_answered_after_the_reader_left_settles_its_draft_and_opens_nothing() {
    let mut model = model();
    write(&mut model, "Begin");
    let first = created(model.submit(PromptDelivery::Steer, &landing()));
    model.abandon_provisional_session();
    let made = holding(
        &snapshot(),
        &first.prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );

    assert!(matches!(
        model.take_created_session(&made),
        CreationTaken::Detached
    ));
    assert!(!model.submission_pending());
}

#[test]
fn a_landing_that_names_nowhere_to_work_refuses_the_prompt_and_keeps_the_draft() {
    let mut model = model();
    write(&mut model, "Begin");

    let submitted = model.submit(
        PromptDelivery::Steer,
        &LandingStand {
            execution_directory: None,
            ..landing()
        },
    );

    assert_eq!(submitted, Submitted::Nothing);
    assert_eq!(
        model.composer_line(),
        Some("Choose a working copy before starting a session")
    );
    assert_eq!(model.drafts().text(&DraftKey::Landing), "Begin");
    assert!(model.provisional().is_none());
}

#[test]
fn a_landing_still_resolving_its_workspace_holds_the_draft_and_says_so() {
    let mut model = model();
    write(&mut model, "Begin");

    let submitted = model.submit(
        PromptDelivery::Steer,
        &LandingStand {
            resolving: Some("shaman".to_owned()),
            ..landing()
        },
    );

    assert_eq!(submitted, Submitted::Nothing);
    assert_eq!(
        model.composer_line(),
        Some("shaman is still resolving; this waits until its server answers")
    );
}

#[test]
fn a_blank_draft_is_refused_with_words_saying_why() {
    let session = snapshot();
    let mut model = open_on(&session);
    write(&mut model, "   ");

    assert_eq!(
        model.submit(PromptDelivery::Steer, &landing()),
        Submitted::Nothing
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
    let intent = PrepareCheckoutRequest {
        id: PreparationId::default(),
        source: ExecutionDirectory {
            path: root().to_path_buf(),
        },
        prompt: PreparationPrompt {
            text: String::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        },
        provider: shaman_protocol::ProviderId::new("codex"),
        intended_session: None,
    };
    let stand = LandingStand {
        new_worktree: Some(intent.clone()),
        ..landing()
    };

    let Submitted::Claimed {
        creation:
            Creation::PrepareCheckout {
                attempt,
                prompt_id,
                request,
            },
        ..
    } = model.submit(PromptDelivery::Steer, &stand)
    else {
        panic!("a new Worktree is prepared first");
    };
    assert_eq!(request.prompt.text, "Begin");
    assert_eq!(
        model.provisional().map(ProvisionalSession::phase),
        Some(ProvisionalSessionPhase::PreparingWorktree)
    );
    assert!(model.awaits_preparation(attempt, prompt_id));
    assert!(!model.awaits_preparation(PreparationAttempt::from_u128(0), prompt_id));

    let destination = ExecutionDirectory {
        path: root().join("worktree"),
    };
    let prepared = Prepared {
        id: intent.id,
        destination: destination.clone(),
        ready: true,
    };
    let PreparationTaken::Create(create) = model.take_preparation(prompt_id, prepared, None, None)
    else {
        panic!("a ready Worktree asks for the Session");
    };
    assert_eq!(create.preparation_id, Some(intent.id));
    assert_eq!(create.execution_directory, destination);
    assert_eq!(
        model.provisional().map(ProvisionalSession::phase),
        Some(ProvisionalSessionPhase::CreatingSession)
    );
}

#[test]
fn an_interrupt_while_the_worktree_is_prepared_gives_the_prompt_back_to_the_landing() {
    let mut model = model();
    write(&mut model, "Begin");
    let stand = LandingStand {
        new_worktree: Some(PrepareCheckoutRequest {
            id: PreparationId::default(),
            source: ExecutionDirectory {
                path: root().to_path_buf(),
            },
            prompt: PreparationPrompt {
                text: String::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            provider: shaman_protocol::ProviderId::new("codex"),
            intended_session: None,
        }),
        ..landing()
    };
    model.submit(PromptDelivery::Steer, &stand);

    assert!(model.withdraw_preparing_claim().is_some());

    assert!(model.provisional().is_none());
    assert!(!model.submission_pending());
    assert_eq!(model.drafts().text(&DraftKey::Landing), "Begin");
}

#[test]
fn a_steer_is_drawn_from_this_clients_hand_until_its_session_delivers_it() {
    let session = snapshot();
    let mut model = open_on(&session);
    write(&mut model, "Look here");
    let steer = admitted(model.submit(PromptDelivery::Steer, &landing()));
    assert_eq!(
        model
            .provisional_prompts(session.session.id)
            .iter()
            .map(|pending| pending.prompt.id)
            .collect::<Vec<_>>(),
        vec![steer.id],
        "drawn before the Server has said anything"
    );

    // Admitted, it is still the Prompt on its way until the Session itself
    // reports it, and it is drawn once either way.
    let reference = model.in_outlook(session.session.id);
    model.take_admission(&reference, steer.id);
    assert!(model.submission_pending());
    let waiting = holding(
        &session,
        &steer,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    land(&mut model, waiting.clone());
    assert!(!model.submission_pending());
    assert_eq!(model.provisional_prompts(session.session.id).len(), 1);
    let mut delivered = waiting.clone();
    delivered.revision = SessionRevision(waiting.revision.0 + 1);
    delivered.prompts[0].status = PromptStatus::Delivered;
    land(&mut model, delivered);
    assert!(model.provisional_prompts(session.session.id).is_empty());
}

#[test]
fn a_queued_prompt_is_listed_while_it_is_on_its_way_and_once_admitted() {
    let session = snapshot();
    let mut model = open_on(&session);
    write(&mut model, "Later");

    let queued = admitted(model.submit(PromptDelivery::Queue, &landing()));

    let listed = model.queued_prompts(session.session.id);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, queued.id);
    assert_eq!(listed[0].text, "Later");
    land(
        &mut model,
        holding(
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
    let prompt = admitted(model.submit(PromptDelivery::Steer, &landing()));

    model.take_admission_failure(&reference, prompt.id, "busy".to_owned());
    let key = DraftKey::Session(reference.clone());
    assert_eq!(model.drafts().text(&key), "Try this");
    assert_eq!(model.composer_line(), Some("busy"));

    land(
        &mut model,
        holding(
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
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    write(&mut model, "Go");
    let prompt = admitted(model.submit(PromptDelivery::Steer, &landing()));
    let waiting = holding(
        &session,
        &prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    land(&mut model, waiting.clone());

    model.await_withdrawal(&reference, None);
    let mut withdrawn = waiting.clone();
    withdrawn.revision = SessionRevision(waiting.revision.0 + 1);
    withdrawn.prompts[0].status = PromptStatus::Cancelled;
    land(&mut model, withdrawn);

    assert_eq!(model.drafts().text(&DraftKey::Session(reference)), "Go");
}

#[test]
fn a_prompt_withdrawn_while_the_reader_writes_again_waits_in_the_composers_history() {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    write(&mut model, "Go");
    let prompt = admitted(model.submit(PromptDelivery::Steer, &landing()));
    let waiting = holding(
        &session,
        &prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    land(&mut model, waiting.clone());
    model.await_withdrawal(&reference, None);
    write(&mut model, "Something else");

    let mut withdrawn = waiting.clone();
    withdrawn.revision = SessionRevision(waiting.revision.0 + 1);
    withdrawn.prompts[0].status = PromptStatus::Cancelled;
    land(&mut model, withdrawn);

    let key = DraftKey::Session(reference);
    assert_eq!(model.drafts().text(&key), "Something else");
    let draft = model.drafts_mut().draft_mut(key);
    draft.recall_previous().expect("the history holds it");
    assert_eq!(draft.text(), "Go");
}

#[test]
fn a_steer_withdrawn_behind_an_unfinished_compaction_comes_back_unasked() {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    write(&mut model, "After the compaction");
    let steer = admitted(model.submit(PromptDelivery::Steer, &landing()));
    let waiting = holding(
        &session,
        &steer,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    land(&mut model, waiting.clone());

    let mut withdrawn = waiting.clone();
    withdrawn.revision = SessionRevision(waiting.revision.0 + 1);
    withdrawn.prompts[0].status = PromptStatus::Cancelled;
    withdrawn.prompts[0].withdrawal = Some(PromptWithdrawal::CompactionUnfinished {
        turn_id: TurnId::new(),
    });
    land(&mut model, withdrawn);

    assert_eq!(
        model.drafts().text(&DraftKey::Session(reference)),
        "After the compaction"
    );
    assert!(model.provisional_prompts(session.session.id).is_empty());
}

#[test]
fn a_subagents_session_refuses_a_prompt() {
    let mut session = snapshot();
    session.session.parent = Some(SessionId::new());
    let mut model = open_on(&session);
    write(&mut model, "Hello");

    assert_eq!(
        model.submit(PromptDelivery::Steer, &landing()),
        Submitted::Nothing
    );
    assert!(!model.submission_pending());
}
