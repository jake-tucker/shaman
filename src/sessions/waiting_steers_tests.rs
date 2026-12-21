//! A steer its Provider has not taken when the Turn it was to steer settles
//! is never recorded in that Turn (ADR 0087): the store's half, with no
//! Provider. Where the Turn completes, the earliest waiting is owed the next
//! Turn's start ahead of every queued Prompt and the rest are bound to the
//! Turn it begins; where it fails or is interrupted, each is withdrawn in the
//! commit that settles it. One its Provider refused is marked, not asked
//! again, and the one steer its writer may cancel.

use crate::{
    protocol::{
        AdmitPromptRequest, CreateSessionRequest, ExecutionDirectory, InitialPrompt, Prompt,
        PromptDelivery, PromptId, PromptStatus, PromptWithdrawal, SessionId, SessionSnapshot,
        TurnId, TurnStatus,
    },
    sessions::{
        DeliveredTurnStatus, InterruptTarget, OpenInterventions, PromptAdmissionDisposition,
        PromptMutationError, ProviderTurnOutcome, SessionStore, SteerSupport, StoreOutcome,
        TrailingCommandOutput,
    },
    storage::{RestoredSessions, StorageRepository, StorageWriter},
};

fn asking(text: &str) -> InitialPrompt {
    InitialPrompt {
        id: PromptId::new(),
        text: text.to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
    }
}

/// A store holding a Session whose first Turn works, answering the Turn.
async fn working(workspace: &std::path::Path) -> (StorageWriter, SessionStore, SessionId, TurnId) {
    let repository = StorageRepository::open(workspace).await.unwrap();
    let (writer, sink) = StorageWriter::spawn(repository);
    let store = SessionStore::new(
        RestoredSessions::default(),
        sink,
        Vec::new(),
        Default::default(),
    );
    let (session_id, turn) = begun(&store, workspace);
    (writer, store, session_id, turn)
}

/// Begins another Session in `store`, answering it and its first Turn, at
/// work.
fn begun(store: &SessionStore, workspace: &std::path::Path) -> (SessionId, TurnId) {
    let StoreOutcome::Created(created) = store
        .create(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: ExecutionDirectory {
                path: workspace.to_owned(),
            },
            prompt: asking("A begins the Session"),
            approval_posture: None,
        })
        .unwrap()
    else {
        panic!("the Session is begun");
    };
    let session_id = created.session.id;
    let turn = store
        .deliver_prompt(
            session_id,
            created.prompts[0].id,
            None,
            DeliveredTurnStatus::Active,
        )
        .unwrap()
        .expect("the first Prompt begins a Turn")
        .turn_id;
    (session_id, turn)
}

/// Admits `text` as `delivery`, answering the Prompt and what it is owed.
fn send(
    store: &SessionStore,
    session_id: SessionId,
    text: &str,
    delivery: PromptDelivery,
) -> (PromptId, PromptAdmissionDisposition) {
    let StoreOutcome::Created(admitted) = store
        .admit(
            session_id,
            AdmitPromptRequest {
                prompt: asking(text),
                delivery,
            },
            Vec::new(),
            None,
        )
        .unwrap()
    else {
        panic!("the Prompt is admitted");
    };
    (admitted.prompt.id, admitted.disposition)
}

/// Admits `text` to steer the working Turn, answering it.
fn steer(store: &SessionStore, session_id: SessionId, text: &str) -> PromptId {
    let (id, disposition) = send(store, session_id, text, PromptDelivery::Steer);
    assert_eq!(disposition, PromptAdmissionDisposition::SteerActive);
    id
}

/// The working Turn `turn`'s Provider refuses the steer `prompt`.
fn refuse(store: &SessionStore, session_id: SessionId, turn: TurnId, prompt: PromptId) {
    store
        .report_steer_failure(
            session_id,
            turn,
            prompt,
            "Provider steering failed: no active turn to steer".to_owned(),
        )
        .unwrap()
        .expect("the steer was waiting");
}

fn settle(store: &SessionStore, session_id: SessionId, turn: TurnId, status: TurnStatus) {
    let trailing_output = TrailingCommandOutput::new();
    let outcome = match status {
        TurnStatus::Completed => ProviderTurnOutcome::Completed { trailing_output },
        TurnStatus::Interrupted => ProviderTurnOutcome::Interrupted { trailing_output },
        _ => ProviderTurnOutcome::Failed {
            trailing_output,
            message: "Provider execution failed".to_owned(),
        },
    };
    store
        .finish_provider_turn(session_id, turn, outcome)
        .unwrap();
}

fn read(snapshot: &SessionSnapshot, prompt: PromptId) -> &Prompt {
    snapshot
        .prompts
        .iter()
        .find(|read| read.id == prompt)
        .expect("the Session holds the Prompt")
}

/// Asserts `prompt` stands in no Turn: no Message holds its words and no
/// Turn took it.
fn stands_nowhere(snapshot: &SessionSnapshot, prompt: PromptId) {
    let read = read(snapshot, prompt);
    assert_eq!(read.taken, None, "{}", read.text);
    assert!(
        !snapshot
            .messages
            .iter()
            .any(|message| message.content == read.text),
        "{} stands in no Turn",
        read.text
    );
}

fn withdrawn_because(snapshot: &SessionSnapshot, prompt: PromptId, turn: TurnId) {
    let read = read(snapshot, prompt);
    assert_eq!(read.status, PromptStatus::Cancelled, "{}", read.text);
    assert_eq!(
        read.withdrawal,
        Some(PromptWithdrawal::TurnEndedFirst { turn_id: turn }),
        "{}",
        read.text
    );
    stands_nowhere(snapshot, prompt);
}

#[tokio::test]
async fn a_refused_steer_is_marked_asked_no_more_and_its_error_stays_in_the_turn() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, turn) = working(&workspace).await;
    let refused = steer(&store, session_id, "B refused");

    refuse(&store, session_id, turn, refused);

    let snapshot = store.snapshot(session_id).unwrap();
    let read = read(&snapshot, refused);
    assert_eq!(read.status, PromptStatus::Pending, "it waits");
    assert_eq!(read.refused_in, Some(turn), "marked refused by the Turn");
    assert!(
        snapshot.activities.iter().any(|activity| matches!(
            activity,
            crate::protocol::Activity::Error { turn_id, text, .. }
                if *turn_id == turn && text.contains("no active turn")
        )),
        "the Error stands in the Turn"
    );
    assert_eq!(
        store.next_pending_steer(session_id, turn).unwrap(),
        None,
        "its Provider is not asked again"
    );
    writer.shutdown().await.unwrap();
}

/// A steer reaching a working Turn whose Provider takes none (ADR 0087)
/// waits as one its Provider refused does, with no Error in the Turn, and
/// begins the next Turn once this one completes.
#[tokio::test]
async fn a_steer_a_provider_taking_none_cannot_take_waits_without_an_error_and_begins_the_next() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, turn) = working(&workspace).await;
    let held = steer(&store, session_id, "B written while A works");

    store
        .hold_unsteerable(session_id, turn, held)
        .unwrap()
        .expect("the steer was waiting");

    let snapshot = store.snapshot(session_id).unwrap();
    let read_held = read(&snapshot, held);
    assert_eq!(read_held.status, PromptStatus::Pending, "it waits");
    assert_eq!(read_held.refused_in, Some(turn));
    assert!(
        !snapshot
            .activities
            .iter()
            .any(|activity| matches!(activity, crate::protocol::Activity::Error { .. })),
        "nothing went wrong, so no Error stands"
    );
    assert_eq!(store.next_pending_steer(session_id, turn).unwrap(), None);
    settle(&store, session_id, turn, TurnStatus::Completed);
    assert_eq!(store.carried_steer_opener(session_id), Some(held));
    writer.shutdown().await.unwrap();
}

#[tokio::test]
async fn steers_waiting_as_their_turn_completes_begin_and_steer_the_next_ahead_of_the_queue() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, first) = working(&workspace).await;
    let (queued, _) = send(&store, session_id, "Q queued first", PromptDelivery::Queue);
    let refused = steer(&store, session_id, "B refused");
    refuse(&store, session_id, first, refused);
    // Never asked: the Provider's closing event comes ahead of it.
    let unasked = steer(&store, session_id, "C never asked");
    let working_since = store.snapshot(session_id).unwrap().session.working_since;

    settle(&store, session_id, first, TurnStatus::Completed);

    let settled = store.snapshot(session_id).unwrap();
    for waiting in [refused, unasked, queued] {
        assert_eq!(read(&settled, waiting).status, PromptStatus::Pending);
        stands_nowhere(&settled, waiting);
    }
    assert_eq!(
        settled.session.working_since, working_since,
        "the Session works on across the settling, owed the next Turn"
    );
    assert_eq!(
        store.carried_steer_opener(session_id),
        Some(refused),
        "the first written begins the next Turn, ahead of the queued Prompt"
    );

    let next = store
        .deliver_prompt(session_id, refused, None, DeliveredTurnStatus::Active)
        .unwrap()
        .expect("the waiting steer begins a Turn");
    assert_eq!(
        next.carried_steers_bound, 1,
        "the other is bound to steer it"
    );
    assert_eq!(
        store
            .next_pending_steer(session_id, next.turn_id)
            .unwrap()
            .map(|prompt| prompt.id),
        Some(unasked),
        "the rest steer the Turn the first began"
    );
    assert_eq!(store.carried_steer_opener(session_id), None);
    let begun = store.snapshot(session_id).unwrap();
    assert_eq!(begun.turns[1].prompt_id, Some(refused));
    assert_eq!(read(&begun, queued).status, PromptStatus::Pending);
    writer.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_steer_refused_again_by_the_turn_it_comes_to_steer_waits_for_that_turn_to_end() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, first) = working(&workspace).await;
    let opener = steer(&store, session_id, "B begins the next");
    let again = steer(&store, session_id, "C refused twice");
    refuse(&store, session_id, first, opener);
    refuse(&store, session_id, first, again);
    settle(&store, session_id, first, TurnStatus::Completed);
    let second = store
        .deliver_prompt(session_id, opener, None, DeliveredTurnStatus::Active)
        .unwrap()
        .unwrap()
        .turn_id;
    assert_eq!(
        store
            .next_pending_steer(session_id, second)
            .unwrap()
            .map(|prompt| prompt.id),
        Some(again),
        "the Turn it comes to steer asks its Provider afresh"
    );

    refuse(&store, session_id, second, again);
    assert_eq!(
        read(&store.snapshot(session_id).unwrap(), again).refused_in,
        Some(second),
        "marked refused by the Turn it came to steer"
    );
    assert_eq!(store.next_pending_steer(session_id, second).unwrap(), None);
    settle(&store, session_id, second, TurnStatus::Completed);

    assert_eq!(store.carried_steer_opener(session_id), Some(again));
    stands_nowhere(&store.snapshot(session_id).unwrap(), again);
    writer.shutdown().await.unwrap();
}

#[tokio::test]
async fn steers_waiting_as_their_turn_fails_or_is_interrupted_are_withdrawn_with_it() {
    for status in [TurnStatus::Failed, TurnStatus::Interrupted] {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store, session_id, turn) = working(&workspace).await;
        let refused = steer(&store, session_id, "B refused");
        refuse(&store, session_id, turn, refused);
        let unasked = steer(&store, session_id, "C never asked");
        let (queued, _) = send(&store, session_id, "Q queued", PromptDelivery::Queue);
        let revision = store.snapshot(session_id).unwrap().revision;

        settle(&store, session_id, turn, status);

        let settled = store.snapshot(session_id).unwrap();
        assert_eq!(
            settled.revision.0,
            revision.0 + 1,
            "{status:?}: one commit settles the Turn and withdraws its steers"
        );
        withdrawn_because(&settled, refused, turn);
        withdrawn_because(&settled, unasked, turn);
        assert_eq!(
            read(&settled, queued).status,
            PromptStatus::Pending,
            "{status:?}: a queued Prompt still waits to begin the next Turn"
        );
        assert_eq!(store.carried_steer_opener(session_id), None);
        writer.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn a_turn_its_lost_connection_fails_withdraws_the_steers_waiting_for_it() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, turn) = working(&workspace).await;
    let waiting = steer(&store, session_id, "B waiting");

    store
        .fail_turn(
            session_id,
            turn,
            TrailingCommandOutput::new(),
            "Provider execution failed: the Provider Session ended before the Turn completed."
                .to_owned(),
            OpenInterventions::TurnEnded,
        )
        .unwrap();

    let failed = store.snapshot(session_id).unwrap();
    withdrawn_because(&failed, waiting, turn);
    assert_eq!(failed.session.working_since, None, "nothing waits on it");
    writer.shutdown().await.unwrap();
}

#[tokio::test]
async fn only_a_refused_steer_waiting_for_its_turn_is_taken_back() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, turn) = working(&workspace).await;
    let asked = steer(&store, session_id, "B on its way to the Agent");
    let refused = steer(&store, session_id, "C refused");
    refuse(&store, session_id, turn, refused);

    assert_eq!(
        store.cancel(session_id, asked).err(),
        Some(PromptMutationError::PromptNotPending),
        "the Agent may already hold a steer its Provider has not refused"
    );
    let cancelled = store.cancel(session_id, refused).unwrap();
    assert_eq!(cancelled.status, PromptStatus::Cancelled);
    assert_eq!(cancelled.withdrawal, None, "its writer asked for it");

    settle(&store, session_id, turn, TurnStatus::Completed);
    let settled = store.snapshot(session_id).unwrap();
    assert_eq!(read(&settled, refused).status, PromptStatus::Cancelled);
    assert_eq!(
        store.carried_steer_opener(session_id),
        Some(asked),
        "the one never refused still begins the next Turn"
    );
    writer.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_refused_steer_carried_to_the_next_turn_is_no_longer_taken_back() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, turn) = working(&workspace).await;
    let refused = steer(&store, session_id, "B refused");
    refuse(&store, session_id, turn, refused);
    settle(&store, session_id, turn, TurnStatus::Completed);

    assert_eq!(
        store.cancel(session_id, refused).err(),
        Some(PromptMutationError::PromptNotPending),
        "it begins the next Turn, and waits for no Turn to end"
    );
    writer.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_interrupt_before_the_next_turn_withdraws_every_carried_steer_to_its_writer_in_one_commit()
 {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, first) = working(&workspace).await;
    let opener = steer(&store, session_id, "B begins the next");
    let behind = steer(&store, session_id, "C steers it");
    settle(&store, session_id, first, TurnStatus::Completed);
    let revision = store.snapshot(session_id).unwrap().revision;

    assert!(
        matches!(
            store.interrupt_or_withdraw(session_id),
            Ok(InterruptTarget::WithdrewSteers)
        ),
        "the interrupt names no Prompt for whoever interrupted to take back"
    );

    let stopped = store.snapshot(session_id).unwrap();
    assert_eq!(stopped.revision.0, revision.0 + 1, "in one commit");
    // Each was written to steer the Turn that completed without taking it.
    withdrawn_because(&stopped, opener, first);
    withdrawn_because(&stopped, behind, first);
    assert_eq!(stopped.session.working_since, None);
    assert_eq!(store.carried_steer_opener(session_id), None);
    writer.shutdown().await.unwrap();
}

/// A Prompt owed a Turn that is no carried steer is withdrawn by an
/// interrupt as before, a plain cancel for whoever interrupted (ADR 0024).
#[tokio::test]
async fn an_interrupt_withdraws_a_prompt_owed_a_turn_that_no_turn_left_waiting_as_before() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, first) = working(&workspace).await;
    settle(&store, session_id, first, TurnStatus::Completed);
    let (owed, disposition) = send(
        &store,
        session_id,
        "B sent to an idle Session",
        PromptDelivery::Steer,
    );
    assert_eq!(disposition, PromptAdmissionDisposition::StartImmediately);

    let Ok(InterruptTarget::WithdrewPrompt(withdrawn)) = store.interrupt_or_withdraw(session_id)
    else {
        panic!("the interrupt withdraws the Prompt the Session works for");
    };
    assert_eq!(withdrawn.id, owed);
    let stopped = store.snapshot(session_id).unwrap();
    assert_eq!(read(&stopped, owed).status, PromptStatus::Cancelled);
    assert_eq!(read(&stopped, owed).withdrawal, None);
    writer.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_turn_failed_as_it_is_delivered_withdraws_the_steers_carried_to_it() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, first) = working(&workspace).await;
    let opener = steer(&store, session_id, "B begins the next");
    let behind = steer(&store, session_id, "C steers it");
    settle(&store, session_id, first, TurnStatus::Completed);

    let failed = store
        .deliver_prompt(
            session_id,
            opener,
            None,
            DeliveredTurnStatus::Failed {
                message: "Worktree unavailable".to_owned(),
            },
        )
        .unwrap()
        .expect("the steer is delivered into a failed Turn");

    let settled = store.snapshot(session_id).unwrap();
    withdrawn_because(&settled, behind, failed.turn_id);
    assert_eq!(failed.carried_steers_bound, 0);
    writer.shutdown().await.unwrap();
}

#[tokio::test]
async fn another_prompts_turn_delivered_first_leaves_the_carried_steers_for_the_turn_they_follow() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, first) = working(&workspace).await;
    let (queued, _) = send(&store, session_id, "Q queued", PromptDelivery::Queue);
    let opener = steer(&store, session_id, "B begins the next");
    let behind = steer(&store, session_id, "C steers it");
    settle(&store, session_id, first, TurnStatus::Completed);

    // A Move failing the queued Prompt at its delivery, say.
    store
        .deliver_prompt(
            session_id,
            queued,
            None,
            DeliveredTurnStatus::Failed {
                message: "Destination Skills are unavailable".to_owned(),
            },
        )
        .unwrap()
        .expect("the queued Prompt is delivered into a failed Turn");
    let after = store.snapshot(session_id).unwrap();
    assert_eq!(
        read(&after, behind).status,
        PromptStatus::Pending,
        "another Prompt's failed Turn was never the steer's to take"
    );
    assert_eq!(store.carried_steer_opener(session_id), Some(opener));

    let next = store
        .deliver_prompt(session_id, opener, None, DeliveredTurnStatus::Active)
        .unwrap()
        .expect("the carried steer begins its Turn");
    assert_eq!(next.carried_steers_bound, 1);
    assert_eq!(
        store
            .next_pending_steer(session_id, next.turn_id)
            .unwrap()
            .map(|prompt| prompt.id),
        Some(behind),
        "the rest steer the Turn the first began"
    );
    writer.shutdown().await.unwrap();
}

/// A steer sent while a completed Turn's steers wait to begin the next, with
/// no Turn to steer, joins them behind the last and steers the Turn the
/// first begins; one binding a Skill keeps a Turn of its own, its Skills
/// judged as that Turn's start; and a queued Prompt promoted then joins them
/// as such a steer would.
#[tokio::test]
async fn a_steer_sent_while_carried_steers_wait_joins_them_in_the_order_written() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, first) = working(&workspace).await;
    let opener = steer(&store, session_id, "B begins the next");
    let behind = steer(&store, session_id, "C steers it");
    settle(&store, session_id, first, TurnStatus::Completed);
    store.begin_continuation(session_id, agent()).unwrap();

    let (joined, disposition) = send(
        &store,
        session_id,
        "D written meanwhile",
        PromptDelivery::Steer,
    );
    assert_eq!(disposition, PromptAdmissionDisposition::SteerNext);
    let StoreOutcome::Created(skilled) = store
        .admit(
            session_id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    skill_invocations: vec![crate::protocol::SkillInvocation {
                        skill_id: crate::protocol::SkillId::new("deploy"),
                        name: "deploy".to_owned(),
                        scope: None,
                        span: crate::protocol::TextSpan { start: 0, end: 7 },
                    }],
                    ..asking("/deploy it")
                },
                delivery: PromptDelivery::Steer,
            },
            Vec::new(),
            None,
        )
        .unwrap()
    else {
        panic!("the Prompt is admitted");
    };
    assert_eq!(
        skilled.disposition,
        PromptAdmissionDisposition::StartImmediately,
        "one binding a Skill begins a Turn of its own"
    );
    let (queued, _) = send(
        &store,
        session_id,
        "E queued meanwhile",
        PromptDelivery::Queue,
    );
    let promoted = store
        .promote(session_id, queued, SteerSupport::Supported)
        .unwrap();
    assert_eq!(promoted.disposition, PromptAdmissionDisposition::SteerNext);
    let continuation = store.snapshot(session_id).unwrap().turns[1].id;
    settle(&store, session_id, continuation, TurnStatus::Completed);

    let next = store
        .deliver_prompt(session_id, opener, None, DeliveredTurnStatus::Active)
        .unwrap()
        .expect("the first waiting begins the next Turn");
    assert_eq!(next.carried_steers_bound, 3);
    let mut steered = Vec::new();
    while let Some(prompt) = store.next_pending_steer(session_id, next.turn_id).unwrap() {
        steered.push(prompt.id);
        store
            .deliver_steer(session_id, next.turn_id, prompt.id)
            .unwrap()
            .expect("the steer is taken");
    }
    assert_eq!(
        steered,
        vec![behind, joined, queued],
        "in the order written"
    );
    writer.shutdown().await.unwrap();
}

/// An interrupt of a Turn begun ahead of the one carried steers were owed, a
/// Continuation here, withdraws them to their writers as one in the gap
/// does, rather than leaving them to begin the Agent again after the stop.
#[tokio::test]
async fn an_interrupt_of_a_continuation_ahead_of_the_carried_steers_withdraws_them() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, first) = working(&workspace).await;
    let opener = steer(&store, session_id, "B begins the next");
    let behind = steer(&store, session_id, "C steers it");
    settle(&store, session_id, first, TurnStatus::Completed);
    store.begin_continuation(session_id, agent()).unwrap();

    assert!(matches!(
        store.interrupt_or_withdraw(session_id),
        Ok(InterruptTarget::Turn(_))
    ));

    let stopped = store.snapshot(session_id).unwrap();
    withdrawn_because(&stopped, opener, first);
    withdrawn_because(&stopped, behind, first);
    assert_eq!(store.carried_steer_opener(session_id), None);
    writer.shutdown().await.unwrap();
}

fn agent() -> crate::protocol::AgentIdentity {
    crate::protocol::AgentIdentity {
        agent: crate::protocol::AgentId::new("controlled-agent"),
        selection: crate::protocol::AgentSelection {
            provider: crate::protocol::ProviderId::new("controlled"),
            model: crate::protocol::ModelId::new("test"),
            options: Vec::new(),
        },
    }
}

/// An interrupt that finds the Subagents of the completed Turn still working
/// stops them, and withdraws the steers that Turn left waiting to their
/// writers with them, rather than beginning the Agent again after the stop.
#[tokio::test]
async fn an_interrupt_reaching_subagents_in_the_gap_withdraws_the_carried_steers() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, first) = working(&workspace).await;
    store
        .create_subagent(
            session_id,
            crate::sessions::StoredSubagentIdentity {
                provider: crate::protocol::ProviderId::new("codex"),
                subagent_id: crate::provider::ProviderSubagentId::new("explorer"),
            },
            "explorer",
            "run the tests",
            None,
        )
        .unwrap();
    let opener = steer(&store, session_id, "B begins the next");
    let behind = steer(&store, session_id, "C steers it");
    settle(&store, session_id, first, TurnStatus::Completed);

    assert!(matches!(
        store.interrupt_or_withdraw(session_id),
        Ok(InterruptTarget::Subagents)
    ));

    let stopped = store.snapshot(session_id).unwrap();
    withdrawn_because(&stopped, opener, first);
    withdrawn_because(&stopped, behind, first);
    assert_eq!(store.carried_steer_opener(session_id), None);
    writer.shutdown().await.unwrap();
}

/// A Turn begun ahead of the one an earlier completed Turn's steers were
/// owed, which completes leaving steers of its own waiting, carries them
/// behind the earlier, in the order written: the earlier first still begins
/// the next Turn, owed it alone, and nothing carried is let go of unbegun.
#[tokio::test]
async fn steers_a_turn_begun_ahead_leaves_wait_behind_those_carried_before() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, first) = working(&workspace).await;
    let opener = steer(&store, session_id, "O begins the next");
    let behind = steer(&store, session_id, "S steers it");
    settle(&store, session_id, first, TurnStatus::Completed);
    // A Prompt owed a Turn of its own whose start reached the Provider first.
    let (ahead, disposition) = send(&store, session_id, "K ahead", PromptDelivery::Queue);
    assert_eq!(disposition, PromptAdmissionDisposition::StartImmediately);
    let ahead_turn = store
        .deliver_prompt(session_id, ahead, None, DeliveredTurnStatus::Active)
        .unwrap()
        .expect("K begins a Turn ahead")
        .turn_id;
    let later = steer(&store, session_id, "R left by K's Turn");
    settle(&store, session_id, ahead_turn, TurnStatus::Completed);

    assert_eq!(store.carried_steer_opener(session_id), Some(opener));
    let owed = |prompt| {
        store.state.lock().unwrap().sessions[&session_id]
            .live()
            .is_some_and(|live| live.turn_start_admissions.contains_key(&prompt))
    };
    assert!(
        owed(opener) && !owed(later),
        "the earlier first alone is owed"
    );
    let next = store
        .deliver_prompt(session_id, opener, None, DeliveredTurnStatus::Active)
        .unwrap()
        .expect("O begins the next Turn");
    let mut steered = Vec::new();
    while let Some(prompt) = store.next_pending_steer(session_id, next.turn_id).unwrap() {
        steered.push(prompt.id);
        store
            .deliver_steer(session_id, next.turn_id, prompt.id)
            .unwrap()
            .expect("the steer is taken");
    }
    assert_eq!(steered, vec![behind, later], "in the order written");
    writer.shutdown().await.unwrap();
}

/// A seeded walk over what can happen to a Session's Turns and Prompts, the
/// gap after a completed Turn among it, in any order: a Turn settling any
/// way, failed outright or by a rejected Agent Selection; steers, a
/// Sidekick's among them, a steer binding a Skill and queued Prompts sent; a
/// steer refused or taken; a Continuation beginning; native Subagents
/// working and settling; a Compaction requested; a Move's binding failing a
/// waiting Prompt's Skills as it applies; an interrupt; a refused steer
/// cancelled; a queued Prompt promoted; and the actor delivering what it
/// begins next, as it chooses, or now and then an owed Prompt ahead of
/// that, which the store must survive. A held Move is the actor delivering
/// nothing for a while, which every walk has.
///
/// After every step: no steer waits with nothing to deliver or withdraw it;
/// no carried set outlives its first; the carried steers stand in the order
/// written, the first alone owed a Turn; a steer that joins them is owed no
/// Turn and leaves the Session's Working where it was; an interrupt that
/// answers while steers are carried withdraws each to its writer under the
/// new reason; the Provider is asked of a Prompt at most once in a Turn;
/// the Turn the first carried steer begins takes the rest, in the order
/// written; nothing withdrawn stands in a Turn, and nothing delivered in one
/// that did not take it. Driven to rest, nothing waits.
#[tokio::test]
async fn no_order_of_events_strands_a_waiting_steer() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    // This 400-seed state-machine walk asserts only in-memory `SessionStore`
    // invariants and never reads SQLite back; discarding saves avoids 12,000+
    // synchronous disk commits while still encoding every `SessionSave`.
    let (writer, sink) = StorageWriter::discard();
    let store = SessionStore::new(
        RestoredSessions::default(),
        sink,
        Vec::new(),
        Default::default(),
    );
    let (sidekick, _) = begun(&store, &workspace);
    for seed in 0..400_u64 {
        let (session_id, _) = begun(&store, &workspace);
        let mut walk = Walk {
            store: &store,
            session_id,
            sidekick,
            seed,
            state: seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1),
            written: 0,
            asked: std::collections::HashSet::new(),
            subagents: 0,
            stopped: false,
            last_asked: std::collections::HashMap::new(),
        };
        for _ in 0..40 {
            walk.step();
            walk.holds();
            if walk.stopped {
                break;
            }
        }
        walk.rest();
        walk.holds();
        let rested = store.snapshot(session_id).unwrap();
        assert!(
            rested
                .prompts
                .iter()
                .all(|prompt| prompt.status != PromptStatus::Pending),
            "seed {seed}: nothing is left waiting: {:?}",
            rested.prompts
        );
    }
    writer.shutdown().await.unwrap();
}

struct Walk<'a> {
    store: &'a SessionStore,
    session_id: SessionId,
    /// Another Session of the store, standing as a Sidekick that sends some
    /// of the Prompts.
    sidekick: SessionId,
    seed: u64,
    state: u64,
    written: usize,
    /// Each Prompt the Provider was asked to take as a steer, by the Turn it
    /// was asked in.
    asked: std::collections::HashSet<(TurnId, PromptId)>,
    subagents: usize,
    /// Whether the Server stopped, and the next restored the Session, which
    /// ends the walk.
    stopped: bool,
    /// Where among the steers of each Turn the last one asked stood.
    last_asked: std::collections::HashMap<TurnId, crate::protocol::PromptOrder>,
}

impl Walk<'_> {
    fn next(&mut self, below: u64) -> u64 {
        self.state = self
            .state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.state >> 33) % below
    }

    fn text(&mut self, what: &str) -> String {
        self.written += 1;
        format!("{what} {}", self.written)
    }

    fn snapshot(&self) -> SessionSnapshot {
        self.store.snapshot(self.session_id).unwrap()
    }

    fn active(&self) -> Option<TurnId> {
        crate::sessions::projection::active_turn_id(&self.snapshot()).unwrap()
    }

    /// The Sessions of the Subagents beneath the walked one.
    fn subagents_beneath(&self) -> Vec<SessionId> {
        self.store
            .state
            .lock()
            .unwrap()
            .subtree(self.session_id)
            .into_iter()
            .skip(1)
            .collect()
    }

    fn carried(&self) -> Vec<PromptId> {
        self.store.state.lock().unwrap().sessions[&self.session_id].carried_ids()
    }

    fn settle(&self, status: TurnStatus) {
        if let Some(turn) = self.active() {
            settle(self.store, self.session_id, turn, status);
        }
    }

    /// What the actor begins next where no Turn works: by the order it
    /// keeps, which the store answers, else the earliest queued; or, where
    /// `ahead` picks one, the owed Prompt it names ahead of that order.
    fn next_start(&self, ahead: Option<u64>) -> Option<PromptId> {
        let state = self.store.state.lock().unwrap();
        let record = &state.sessions[&self.session_id];
        let carried = record.carried_opener();
        let empty_admissions = std::collections::HashMap::new();
        let admissions = record
            .live()
            .map_or(&empty_admissions, |live| &live.turn_start_admissions);
        let owed =
            crate::sessions::projection::undelivered_turn_starts(&record.snapshot, admissions)
                .map(|prompt| prompt.id)
                .filter(|id| Some(*id) != carried)
                .collect::<Vec<_>>();
        if let Some(pick) = ahead
            && !owed.is_empty()
        {
            return Some(owed[pick as usize % owed.len()]);
        }
        record
            .next_owed_start()
            .map(|prompt| prompt.id)
            .or_else(|| {
                crate::sessions::prompts::earliest_pending_prompt(
                    &record.snapshot.prompts,
                    PromptDelivery::Queue,
                )
                .map(|prompt| prompt.id)
            })
    }

    fn deliver(&self, failed: bool, ahead: Option<u64>) {
        if self.active().is_some() {
            return;
        }
        let Some(prompt) = self.next_start(ahead) else {
            return;
        };
        let carried = self.carried();
        let status = if failed {
            DeliveredTurnStatus::Failed {
                message: "Provider execution failed".to_owned(),
            }
        } else {
            DeliveredTurnStatus::Active
        };
        let delivered = self
            .store
            .deliver_prompt(self.session_id, prompt, None, status)
            .unwrap();
        // The Turn the first carried steer begins takes the rest, in the
        // order written.
        if !failed
            && carried.first() == Some(&prompt)
            && let Some(delivered) = delivered
        {
            let state = self.store.state.lock().unwrap();
            let record = &state.sessions[&self.session_id];
            let waiting = carried[1..]
                .iter()
                .copied()
                .filter(|id| {
                    record
                        .snapshot
                        .prompts
                        .iter()
                        .any(|read| read.id == *id && read.status == PromptStatus::Pending)
                })
                .collect::<Vec<_>>();
            let bound = waiting
                .iter()
                .filter(|id| {
                    record.live().and_then(|live| live.steer_targets.get(id))
                        == Some(&delivered.turn_id)
                })
                .count();
            assert_eq!(
                (delivered.carried_steers_bound, bound),
                (waiting.len(), waiting.len()),
                "seed {}: the first carried steer's Turn takes the rest",
                self.seed
            );
        }
    }

    /// Asks the Provider of the active Turn for the steer the actor would
    /// send it next, which it refuses or takes.
    fn ask(&mut self, refused: bool) {
        let Some(turn) = self.active() else { return };
        let Some(prompt) = self
            .store
            .next_pending_steer(self.session_id, turn)
            .unwrap()
        else {
            return;
        };
        assert!(
            self.asked.insert((turn, prompt.id)),
            "seed {}: {} is asked of its Provider once in a Turn",
            self.seed,
            prompt.text
        );
        // A Turn's steers are asked in the order each became a steer.
        let order =
            self.store.state.lock().unwrap().sessions[&self.session_id].steer_order(&prompt);
        if let Some(before) = self.last_asked.insert(turn, order) {
            assert!(
                before < order,
                "seed {}: {} is asked in the order it became a steer",
                self.seed,
                prompt.text
            );
        }
        if refused {
            refuse(self.store, self.session_id, turn, prompt.id);
        } else {
            self.store
                .deliver_steer(self.session_id, turn, prompt.id)
                .unwrap();
        }
    }

    /// Sends `text` as `delivery` says, by `author`, binding `skills`, and
    /// holds that a steer joining the carried ones is owed no Turn and moves
    /// the Session's Working nowhere.
    fn send(
        &mut self,
        what: &str,
        delivery: PromptDelivery,
        author: Option<crate::protocol::Author>,
        skills: bool,
    ) {
        let text = self.text(what);
        let working_since = self.snapshot().session.working_since;
        let carried = !self.carried().is_empty()
            && self.active().is_none_or(|turn| {
                !self
                    .snapshot()
                    .turns
                    .iter()
                    .any(|held| held.id == turn && held.accepts_steer())
            });
        let skill_invocations = if skills {
            vec![crate::protocol::SkillInvocation {
                skill_id: crate::protocol::SkillId::new("review"),
                name: "review".to_owned(),
                scope: None,
                span: crate::protocol::TextSpan { start: 0, end: 7 },
            }]
        } else {
            Vec::new()
        };
        let Ok(StoreOutcome::Created(admitted)) = self.store.admit(
            self.session_id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    skill_invocations,
                    ..asking(&text)
                },
                delivery,
            },
            Vec::new(),
            author,
        ) else {
            return;
        };
        if admitted.disposition == PromptAdmissionDisposition::SteerNext {
            assert!(
                carried,
                "seed {}: only a steer sent while steers are carried joins them",
                self.seed
            );
            let state = self.store.state.lock().unwrap();
            let record = &state.sessions[&self.session_id];
            assert!(
                !record.live().is_some_and(|live| live
                    .turn_start_admissions
                    .contains_key(&admitted.prompt.id)),
                "seed {}: a steer that joins is owed no Turn of its own",
                self.seed
            );
            assert_eq!(
                record.snapshot.session.working_since, working_since,
                "seed {}: a steer that joins moves Working nowhere",
                self.seed
            );
        }
    }

    fn interrupt(&self) {
        let carried = self.carried();
        let interrupted = self.store.interrupt_or_withdraw(self.session_id);
        if interrupted.is_ok() && !carried.is_empty() {
            let snapshot = self.snapshot();
            assert!(
                self.carried().is_empty(),
                "seed {}: none is carried past an interrupt",
                self.seed
            );
            for id in &carried {
                let read = read(&snapshot, *id);
                assert!(
                    read.status != PromptStatus::Pending,
                    "seed {}: {} is withdrawn by the interrupt",
                    self.seed,
                    read.text
                );
                if read.status == PromptStatus::Cancelled {
                    assert!(
                        matches!(
                            read.withdrawal,
                            Some(PromptWithdrawal::TurnEndedFirst { .. })
                        ),
                        "seed {}: {} goes back to its writer under the new reason",
                        self.seed,
                        read.text
                    );
                }
            }
        }
        if let Ok(InterruptTarget::Turn(_) | InterruptTarget::Subagents) = interrupted {
            self.settle(TurnStatus::Interrupted);
            for subagent in self.subagents_beneath() {
                if let Some(turn) = crate::sessions::projection::active_turn_id(
                    &self.store.snapshot(subagent).unwrap(),
                )
                .unwrap()
                {
                    settle(self.store, subagent, turn, TurnStatus::Interrupted);
                }
            }
        }
    }

    fn step(&mut self) {
        let session_id = self.session_id;
        // The events that can come next, weighted by where the Session
        // stands: a Turn at work, the gap after a completed Turn with steers
        // carried, or neither.
        const WORKING: &[u64] = &[
            0, 0, 1, 2, 3, 3, 4, 5, 6, 7, 8, 8, 9, 9, 11, 12, 13, 14, 15, 16, 17,
        ];
        const GAP: &[u64] = &[3, 4, 5, 6, 6, 7, 10, 11, 13, 17, 18, 19, 20, 20, 20, 20];
        const IDLE: &[u64] = &[3, 5, 6, 10, 11, 18, 20, 20];
        let events = if self.active().is_some() {
            WORKING
        } else if self.carried().is_empty() {
            IDLE
        } else {
            GAP
        };
        let event = events[self.next(events.len() as u64) as usize];
        match event {
            0 => self.settle(TurnStatus::Completed),
            1 => self.settle(TurnStatus::Failed),
            2 => self.settle(TurnStatus::Interrupted),
            3 | 4 => self.send("steer", PromptDelivery::Steer, None, false),
            5 => self.send("$review skill steer", PromptDelivery::Steer, None, true),
            6 => self.send("queued", PromptDelivery::Queue, None, false),
            7 => {
                let sidekick = Some(crate::protocol::Author::Sidekick {
                    session_id: self.sidekick,
                    title: "A sidekick".to_owned(),
                });
                self.send("sidekick's steer", PromptDelivery::Steer, sidekick, false);
            }
            8 | 9 => {
                let refused = self.next(2) == 0;
                self.ask(refused);
            }
            10 => {
                if self.active().is_none() {
                    self.store.begin_continuation(session_id, agent()).unwrap();
                }
            }
            11 => self.interrupt(),
            12 => {
                let active = self.active();
                let refused = self
                    .snapshot()
                    .prompts
                    .into_iter()
                    .find(|prompt| prompt.waits_refused(active));
                if let Some(prompt) = refused {
                    self.store.cancel(session_id, prompt.id).unwrap();
                }
            }
            13 => {
                let queued = self.snapshot().prompts.into_iter().find(|prompt| {
                    prompt.status == PromptStatus::Pending
                        && prompt.delivery == PromptDelivery::Queue
                });
                if let Some(prompt) = queued {
                    let _ = self
                        .store
                        .promote(session_id, prompt.id, SteerSupport::Supported);
                }
            }
            14 => {
                // A lost connection or a failure the actor reports; or the
                // Server stopping, whose next one restores the Session,
                // withdrawing every Prompt still waiting (ADR 0029).
                if let Some(turn) = self.active() {
                    let stops = self.next(3) == 0;
                    let interventions = if stops {
                        OpenInterventions::Abandoned
                    } else {
                        OpenInterventions::TurnEnded
                    };
                    self.store
                        .fail_turn(
                            session_id,
                            turn,
                            TrailingCommandOutput::new(),
                            "Provider execution failed".to_owned(),
                            interventions,
                        )
                        .unwrap();
                    if stops {
                        let mut state = self.store.state.lock().unwrap();
                        state.withdraw_stranded_prompts(&self.store.storage, [session_id]);
                        state
                            .sessions
                            .get_mut(&session_id)
                            .unwrap()
                            .forget_carried();
                        self.stopped = true;
                    }
                }
            }
            15 => {
                // The Provider rejects the Agent Selection of a prompted Turn.
                if let Some(turn) = self.active()
                    && self
                        .snapshot()
                        .turns
                        .iter()
                        .any(|held| held.id == turn && held.prompt_id.is_some())
                {
                    self.store
                        .reject_agent_selection(
                            session_id,
                            turn,
                            TrailingCommandOutput::new(),
                            "the Model is unavailable".to_owned(),
                        )
                        .unwrap();
                }
            }
            16 => {
                // A native Subagent the working Turn spawns, working on.
                if self.active().is_some() {
                    self.subagents += 1;
                    self.store
                        .create_subagent(
                            session_id,
                            crate::sessions::StoredSubagentIdentity {
                                provider: crate::protocol::ProviderId::new("codex"),
                                subagent_id: crate::provider::ProviderSubagentId::new(format!(
                                    "explorer-{}",
                                    self.subagents
                                )),
                            },
                            "explorer",
                            "map the seams",
                            None,
                        )
                        .unwrap();
                }
            }
            17 => {
                // A Subagent settles of itself.
                for subagent in self.subagents_beneath() {
                    if let Some(turn) = crate::sessions::projection::active_turn_id(
                        &self.store.snapshot(subagent).unwrap(),
                    )
                    .unwrap()
                    {
                        settle(self.store, subagent, turn, TurnStatus::Completed);
                        break;
                    }
                }
            }
            18 => {
                // A Compaction asked for, refused unless the Session is idle.
                let _ = self.store.begin_requested_compaction(session_id, None);
            }
            19 => {
                // A Move applying binds a waiting Prompt's Skills anew, and
                // fails it at its delivery where the destination has none.
                let skilled = self.snapshot().prompts.into_iter().find(|prompt| {
                    prompt.status == PromptStatus::Pending && !prompt.skill_invocations.is_empty()
                });
                if let Some(prompt) = skilled
                    && self.active().is_none()
                {
                    self.store
                        .deliver_prompt(
                            session_id,
                            prompt.id,
                            None,
                            DeliveredTurnStatus::Failed {
                                message: "Destination Skills are unavailable".to_owned(),
                            },
                        )
                        .unwrap();
                }
            }
            _ => {
                // While steers are carried, as often as not a Prompt owed a
                // Turn of its own is begun ahead of them.
                let failed = self.next(4) == 0;
                let odds = if self.carried().is_empty() { 3 } else { 2 };
                let ahead = (self.next(odds) == 0).then(|| self.next(4));
                self.deliver(failed, ahead);
            }
        }
    }

    /// Drives the Session to rest as its actor and Provider would: each Turn
    /// takes the steers bound to it and completes, a Subagent settles, and
    /// what is owed next begins.
    fn rest(&mut self) {
        for _ in 0..400 {
            for subagent in self.subagents_beneath() {
                if let Some(turn) = crate::sessions::projection::active_turn_id(
                    &self.store.snapshot(subagent).unwrap(),
                )
                .unwrap()
                {
                    settle(self.store, subagent, turn, TurnStatus::Completed);
                }
            }
            if let Some(turn) = self.active() {
                while self
                    .store
                    .next_pending_steer(self.session_id, turn)
                    .unwrap()
                    .is_some()
                {
                    self.ask(false);
                }
                settle(self.store, self.session_id, turn, TurnStatus::Completed);
            } else if self.next_start(None).is_some() {
                self.deliver(false, None);
            } else {
                return;
            }
        }
        panic!("seed {}: the Session comes to rest", self.seed);
    }

    /// Asserts the invariants of a waiting steer hold of the Session now.
    fn holds(&self) {
        let seed = self.seed;
        let state = self.store.state.lock().unwrap();
        let record = &state.sessions[&self.session_id];
        let snapshot = &record.snapshot;
        let active = crate::sessions::projection::active_turn_id(snapshot).unwrap();
        let carried = record.carried_ids();
        let order = |id: &PromptId| {
            snapshot
                .prompts
                .iter()
                .find(|prompt| prompt.id == *id)
                .map(|prompt| record.steer_order(prompt))
        };
        if let Some(first) = carried.first() {
            let waiting = |id: &PromptId| {
                snapshot
                    .prompts
                    .iter()
                    .any(|prompt| prompt.id == *id && prompt.status == PromptStatus::Pending)
            };
            if waiting(first) {
                assert!(
                    record
                        .live()
                        .is_some_and(|live| live.turn_start_admissions.contains_key(first)),
                    "seed {seed}: the carried first is owed the next Turn's start"
                );
                assert!(
                    carried[1..].iter().all(|id| {
                        !record
                            .live()
                            .is_some_and(|live| live.turn_start_admissions.contains_key(id))
                    }),
                    "seed {seed}: the first alone of the carried steers is owed a Turn"
                );
                // In the order each became a steer: a queued Prompt
                // promoted became one at its promotion.
                assert!(
                    carried
                        .windows(2)
                        .all(|pair| order(&pair[0]) < order(&pair[1])),
                    "seed {seed}: the carried steers stand in the order written"
                );
            } else {
                assert!(
                    !carried.iter().any(waiting),
                    "seed {seed}: no carried steer outlives its first: {carried:?}"
                );
            }
        }
        for prompt in &snapshot.prompts {
            // A Prompt a rejected Agent Selection restores carries its
            // words under a new identity, so its Messages are told apart by
            // nothing a reading holds: its words are passed over.
            let restored = snapshot
                .prompts
                .iter()
                .filter(|other| other.text == prompt.text)
                .count()
                > 1;
            let stood_in = snapshot
                .messages
                .iter()
                .filter(|message| !restored && message.content == prompt.text)
                .map(|message| message.turn_id)
                .collect::<Vec<_>>();
            match prompt.status {
                PromptStatus::Pending if prompt.delivery == PromptDelivery::Steer => {
                    let owed = record
                        .live()
                        .is_some_and(|live| live.turn_start_admissions.contains_key(&prompt.id));
                    let bound = active.is_some()
                        && record
                            .live()
                            .and_then(|live| live.steer_targets.get(&prompt.id))
                            == active.as_ref();
                    assert!(
                        owed || bound || carried.contains(&prompt.id),
                        "seed {seed}: {} waits with nothing to deliver or withdraw it",
                        prompt.text
                    );
                    assert!(stood_in.is_empty(), "seed {seed}: {}", prompt.text);
                }
                PromptStatus::Cancelled => {
                    assert_eq!(prompt.taken, None, "seed {seed}: {}", prompt.text);
                    assert!(stood_in.is_empty(), "seed {seed}: {}", prompt.text);
                }
                PromptStatus::Delivered if prompt.delivery == PromptDelivery::Steer => {
                    let took = prompt.taken.map(|taken| taken.turn_id);
                    assert!(took.is_some(), "seed {seed}: {} was taken", prompt.text);
                    if !restored {
                        assert_eq!(
                            stood_in,
                            took.into_iter().collect::<Vec<_>>(),
                            "seed {seed}: {} stands in the Turn that took it alone",
                            prompt.text
                        );
                    }
                }
                _ => {}
            }
        }
    }
}

/// A Prompt owed a Turn of its own, older than the steers a completed Turn
/// left waiting — sent while the Session's first Turn was still starting —
/// does not shield them from an interrupt in the gap: the interrupt reads
/// what the actor would begin next, the carried steer, and withdraws every
/// carried steer to its writer, leaving the older Prompt owed and next to
/// begin (ADR 0087).
#[tokio::test]
async fn an_interrupt_in_the_gap_withdraws_the_carried_steers_ahead_of_an_older_prompt_owed_a_turn()
{
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let repository = StorageRepository::open(&workspace).await.unwrap();
    let (writer, sink) = StorageWriter::spawn(repository);
    let store = SessionStore::new(
        RestoredSessions::default(),
        sink,
        Vec::new(),
        Default::default(),
    );
    let StoreOutcome::Created(created) = store
        .create(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: ExecutionDirectory {
                path: workspace.clone(),
            },
            prompt: asking("A begins the Session"),
            approval_posture: None,
        })
        .unwrap()
    else {
        panic!("the Session is begun");
    };
    let session_id = created.session.id;
    let (older, disposition) = send(
        &store,
        session_id,
        "B sent as A starts",
        PromptDelivery::Steer,
    );
    assert_eq!(disposition, PromptAdmissionDisposition::StartImmediately);
    let first = store
        .deliver_prompt(
            session_id,
            created.prompts[0].id,
            None,
            DeliveredTurnStatus::Active,
        )
        .unwrap()
        .expect("A begins the first Turn")
        .turn_id;
    let opener = steer(&store, session_id, "S1 begins the next");
    let behind = steer(&store, session_id, "S2 steers it");
    settle(&store, session_id, first, TurnStatus::Completed);

    assert!(
        matches!(
            store.interrupt_or_withdraw(session_id),
            Ok(InterruptTarget::WithdrewSteers)
        ),
        "the interrupt reads the carried steer the actor would begin next"
    );

    let stopped = store.snapshot(session_id).unwrap();
    withdrawn_because(&stopped, opener, first);
    withdrawn_because(&stopped, behind, first);
    assert_eq!(read(&stopped, older).status, PromptStatus::Pending);
    assert!(
        store.owes_a_turn_start(session_id),
        "the older Prompt is still owed its Turn, next to begin"
    );
    writer.shutdown().await.unwrap();
}

/// The steers asked of a Turn, in the order its Provider is asked them.
fn asked_in_order(store: &SessionStore, session_id: SessionId, turn: TurnId) -> Vec<PromptId> {
    let mut asked = Vec::new();
    while let Some(prompt) = store.next_pending_steer(session_id, turn).unwrap() {
        asked.push(prompt.id);
        store
            .deliver_steer(session_id, turn, prompt.id)
            .unwrap()
            .expect("the steer is taken");
    }
    asked
}

/// A steer's place among a Turn's steers is when it became one: a Prompt
/// queued before the carried steers were written and promoted after joins
/// behind them, and is asked after them, not by when it was queued (#837,
/// ADR 0087).
#[tokio::test]
async fn a_prompt_promoted_in_the_gap_is_asked_after_the_steers_carried_before_it() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, first) = working(&workspace).await;
    let (queued, _) = send(&store, session_id, "P queued first", PromptDelivery::Queue);
    let opener = steer(&store, session_id, "O begins the next");
    let behind = steer(&store, session_id, "R steers it");
    settle(&store, session_id, first, TurnStatus::Completed);
    let promoted = store
        .promote(session_id, queued, SteerSupport::Supported)
        .unwrap();
    assert_eq!(promoted.disposition, PromptAdmissionDisposition::SteerNext);

    let next = store
        .deliver_prompt(session_id, opener, None, DeliveredTurnStatus::Active)
        .unwrap()
        .expect("O begins the next Turn");
    assert_eq!(
        asked_in_order(&store, session_id, next.turn_id),
        vec![behind, queued],
        "P became a steer after R was written"
    );
    writer.shutdown().await.unwrap();
}

/// Carried again by the Turn it was carried to, a promoted Prompt still
/// stands where it became a steer: the earlier steer begins the Turn after.
#[tokio::test]
async fn a_prompt_promoted_in_the_gap_and_carried_again_does_not_begin_the_turn_ahead_of_an_earlier_steer()
 {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, first) = working(&workspace).await;
    let (queued, _) = send(&store, session_id, "P queued first", PromptDelivery::Queue);
    let opener = steer(&store, session_id, "O begins the next");
    let behind = steer(&store, session_id, "R steers it");
    settle(&store, session_id, first, TurnStatus::Completed);
    store
        .promote(session_id, queued, SteerSupport::Supported)
        .unwrap();
    let next = store
        .deliver_prompt(session_id, opener, None, DeliveredTurnStatus::Active)
        .unwrap()
        .expect("O begins the next Turn");

    // Neither is asked before the Turn they steer completes.
    settle(&store, session_id, next.turn_id, TurnStatus::Completed);

    assert_eq!(
        store.carried_steer_opener(session_id),
        Some(behind),
        "R became a steer before P did"
    );
    writer.shutdown().await.unwrap();
}

/// Outside the gap too: a queued Prompt promoted under a working Turn is
/// asked after the steers written before its promotion (#837).
#[tokio::test]
async fn a_prompt_promoted_under_a_working_turn_is_asked_after_the_steers_written_before_it() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = crate::paths::canonical(directory.path()).unwrap();
    let (writer, store, session_id, first) = working(&workspace).await;
    let (queued, _) = send(&store, session_id, "P queued first", PromptDelivery::Queue);
    let earlier = steer(&store, session_id, "R steered before P's promotion");
    let promoted = store
        .promote(session_id, queued, SteerSupport::Supported)
        .unwrap();
    assert_eq!(
        promoted.disposition,
        PromptAdmissionDisposition::SteerActive
    );
    let later = steer(&store, session_id, "S steered after it");

    assert_eq!(
        asked_in_order(&store, session_id, first),
        vec![earlier, queued, later],
        "each in the order it became a steer"
    );
    writer.shutdown().await.unwrap();
}
