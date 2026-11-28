//! The Session side of the model through its one entrance, headless: no
//! Server and no runtime, only events and commands in and transitions and
//! readings out. A reader begins a Provisional Session from the Landing,
//! sends a Prompt, steers the Turn it began, queues another and promotes it,
//! and interrupts.

use std::time::Instant;

use shaman_protocol::{
    ExecutionDirectoryStatus, InitialPrompt, Prompt, PromptDelivery, PromptOrder, PromptStatus,
    SessionRevision, SessionSnapshot, SessionTimestamp, Turn, TurnId, TurnStatus, Workspace,
};

use super::*;
use crate::{
    draft::DraftKey,
    fixtures::{root, snapshot},
    keys::CommandMode,
};

fn reach() -> InterruptReach {
    InterruptReach {
        subagents_working: false,
        now: Instant::now(),
    }
}

fn landing() -> LandingStand {
    LandingStand {
        execution_directory: Some(root().to_path_buf()),
        execution_status: ExecutionDirectoryStatus::Available,
        new_worktree: None,
        resolving: None,
    }
}

/// The reader writes `text` at the end of the draft in view.
fn write(model: &mut ClientModel, text: &str) {
    let key = model.draft_in_view();
    let draft = model.drafts_mut().draft_mut(key);
    let end = draft.text().len();
    draft.replace(end..end, text).expect("the end is a span");
}

fn command(model: &mut ClientModel, command: ModelCommand) -> Applied {
    model
        .apply(ModelEvent::Command(command))
        .expect("a command lands")
}

fn submit(model: &mut ClientModel, delivery: PromptDelivery) -> Applied {
    command(
        model,
        ModelCommand::Submit {
            delivery,
            landing: landing(),
        },
    )
}

fn land(model: &mut ClientModel, session: &SessionSnapshot) -> Applied {
    model
        .apply(ModelEvent::Session {
            event: SessionEvent::snapshot(session.clone()),
            reach: reach(),
        })
        .expect("a snapshot lands")
}

fn turn(prompt: &InitialPrompt, status: TurnStatus) -> Turn {
    Turn {
        id: TurnId::new(),
        prompt_id: Some(prompt.id),
        compaction_requested: None,
        agent: None,
        status,
        started_at: Some(SessionTimestamp(1_000)),
        settled_at: None,
        last_output_at: None,
        usage: None,
        cost: None,
        cost_basis: None,
        cost_details: None,
        model_shares: Vec::new(),
    }
}

/// `session` a revision on, holding `prompt` delivered as `delivery` and
/// standing at `status`.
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

fn admitted(applied: &Applied) -> (SessionReference, AdmitPromptRequest) {
    match &applied.transition {
        ModelTransition::AdmitPrompt { session, request } => (session.clone(), request.clone()),
        other => panic!("expected an admission, got {other:?}"),
    }
}

#[test]
fn a_reader_begins_a_session_sends_steers_queues_and_interrupts() {
    let mut model = ClientModel::new(Workspace::directory(root().to_path_buf()));

    // The Landing's first Prompt claims a Provisional Session and asks for it.
    write(&mut model, "Fix the bug");
    let applied = submit(&mut model, PromptDelivery::Steer);
    assert_eq!(
        applied.submitted,
        Some(SubmissionOutcome::Claimed { retried: false })
    );
    let ModelTransition::CreateSession(creation) = applied.transition else {
        panic!("the claim asks for its Session");
    };
    let first = creation.prompt;
    assert_eq!(
        model.provisional().map(|claim| claim.prompt().id),
        Some(first.id)
    );
    assert_eq!(model.composer_line(), None);

    // The Server answers with the Session it made, Working on that Prompt,
    // which stands in the claim's place.
    let mut made = holding(
        &snapshot(),
        &first,
        PromptDelivery::Steer,
        PromptStatus::Delivered,
    );
    made.turns = vec![turn(&first, TurnStatus::Active)];
    let applied = model
        .apply(ModelEvent::SessionCreated {
            snapshot: Box::new(made.clone()),
            reach: reach(),
        })
        .expect("the Session lands");
    assert!(applied.released.is_some(), "the claim is let go of");
    assert_eq!(applied.transition, ModelTransition::Continue);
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
    assert!(
        model
            .provisional_prompts(made.session.id)
            .iter()
            .any(|pending| pending.prompt.id == steer.prompt.id)
    );
    model
        .apply(ModelEvent::PromptAdmitted {
            session: session.clone(),
            prompt_id: steer.prompt.id,
        })
        .expect("the answer lands");
    let steering = holding(
        &made,
        &steer.prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    land(&mut model, &steering);
    assert!(!model.submission_pending());
    assert!(model.drafts().is_empty(&DraftKey::Session(session.clone())));

    // A Prompt queued waits to begin a Turn of its own, and the reader takes
    // the queue to promote it to a steer of the working Turn.
    write(&mut model, "Then update the changelog");
    let applied = submit(&mut model, PromptDelivery::Queue);
    let (_, queued) = admitted(&applied);
    assert_eq!(queued.delivery, PromptDelivery::Queue);
    model
        .apply(ModelEvent::PromptAdmitted {
            session: session.clone(),
            prompt_id: queued.prompt.id,
        })
        .expect("the answer lands");
    let waiting = holding(
        &steering,
        &queued.prompt,
        PromptDelivery::Queue,
        PromptStatus::Pending,
    );
    land(&mut model, &waiting);
    command(&mut model, ModelCommand::OpenQueuedPrompts);
    assert_eq!(
        model.command_mode(),
        CommandMode::QueuedPrompts {
            selected: queued.prompt.id
        }
    );
    let applied = command(&mut model, ModelCommand::PromoteSelectedPrompt);
    assert_eq!(
        applied.transition,
        ModelTransition::PromotePrompt {
            session: session.clone(),
            prompt_id: queued.prompt.id
        }
    );
    assert_eq!(model.command_mode(), CommandMode::Composer);

    // The interrupt asks for a second press, then stops the working Turn.
    let applied = command(&mut model, ModelCommand::RequestInterrupt(reach()));
    assert_eq!(applied.transition, ModelTransition::Continue);
    assert!(matches!(
        model.command_mode(),
        CommandMode::InterruptConfirmation {
            turn_id: Some(_),
            ..
        }
    ));
    let applied = command(&mut model, ModelCommand::ConfirmInterrupt(reach()));
    assert_eq!(
        applied.transition,
        ModelTransition::InterruptSession { session }
    );
    assert_eq!(model.command_mode(), CommandMode::Composer);
}

#[test]
fn an_interrupt_confirmed_while_the_session_is_claimed_is_sent_once_it_arrives() {
    let mut model = ClientModel::new(Workspace::directory(root().to_path_buf()));
    write(&mut model, "Begin");
    let ModelTransition::CreateSession(creation) =
        submit(&mut model, PromptDelivery::Steer).transition
    else {
        panic!("the claim asks for its Session");
    };

    command(&mut model, ModelCommand::RequestInterrupt(reach()));
    let applied = command(&mut model, ModelCommand::ConfirmInterrupt(reach()));
    assert_eq!(
        applied.transition,
        ModelTransition::Continue,
        "nothing to send it to yet"
    );

    let mut made = snapshot();
    made.session.working_since = Some(SessionTimestamp(1));
    let made = holding(
        &made,
        &creation.prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    let applied = model
        .apply(ModelEvent::SessionCreated {
            snapshot: Box::new(made.clone()),
            reach: reach(),
        })
        .expect("the Session lands");
    let session = model.in_outlook(made.session.id);
    assert_eq!(
        applied.transition,
        ModelTransition::InterruptSession {
            session: session.clone()
        }
    );

    // The Prompt the interrupt withdraws comes back to the draft.
    let mut withdrawn = made.clone();
    withdrawn.revision = SessionRevision(made.revision.0 + 1);
    withdrawn.prompts[0].status = PromptStatus::Cancelled;
    land(&mut model, &withdrawn);
    assert_eq!(model.drafts().text(&DraftKey::Session(session)), "Begin");
}

#[test]
fn a_refused_creation_is_retried_through_the_entrance_under_the_same_prompt() {
    let mut model = ClientModel::new(Workspace::directory(root().to_path_buf()));
    write(&mut model, "Begin");
    let ModelTransition::CreateSession(first) =
        submit(&mut model, PromptDelivery::Steer).transition
    else {
        panic!("the claim asks for its Session");
    };

    let applied = model
        .apply(ModelEvent::SessionCreationFailed {
            prompt_id: first.prompt.id,
            code: None,
            error: "no room".to_owned(),
        })
        .expect("the refusal lands");
    assert!(applied.released.is_none(), "the claim stands, refused");

    let applied = submit(&mut model, PromptDelivery::Steer);
    assert_eq!(
        applied.submitted,
        Some(SubmissionOutcome::Claimed { retried: true })
    );
    let ModelTransition::CreateSession(again) = applied.transition else {
        panic!("the retry asks for the Session again");
    };
    assert_eq!(again.prompt.id, first.prompt.id);
}

#[test]
fn a_snapshot_through_the_entrance_reports_the_claim_it_let_go_of() {
    let mut model = ClientModel::new(Workspace::directory(root().to_path_buf()));
    write(&mut model, "Begin");
    submit(&mut model, PromptDelivery::Steer);
    let claim = model.provisional().map(|claim| claim.session_id());

    let applied = land(&mut model, &snapshot());

    assert_eq!(
        applied.released.map(|released| released.session_id()),
        claim
    );
    assert!(applied.taken.is_some_and(|taken| taken.landed));
}

#[test]
fn an_agent_selection_choice_and_its_answers_go_through_the_entrance() {
    let mut model = ClientModel::new(Workspace::directory(root().to_path_buf()));
    let selection = AgentSelection {
        provider: shaman_protocol::ProviderId::new("claude"),
        model: shaman_protocol::ModelId::new("deep"),
        options: Vec::new(),
    };

    let applied = command(
        &mut model,
        ModelCommand::ChooseAgentSelection(selection.clone()),
    );
    assert_eq!(
        applied.transition,
        ModelTransition::ConfirmLandingAgentSelection(selection.clone())
    );
    model
        .apply(ModelEvent::LandingAgentSelectionConfirmed(
            selection.clone(),
        ))
        .expect("the answer lands");

    assert_eq!(model.landing_agent_selection(), Some(&selection));
    write(&mut model, "Begin");
    let ModelTransition::CreateSession(creation) =
        submit(&mut model, PromptDelivery::Steer).transition
    else {
        panic!("the claim asks for its Session");
    };
    assert_eq!(creation.agent_selection, Some(selection));
}
