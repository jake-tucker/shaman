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
        PromptMutationError, ProviderTurnOutcome, SessionStore, StoreOutcome,
        TrailingCommandOutput,
    },
    storage::{RestoredSessions, StorageRepository, StorageWriter},
};

fn asking(text: &str) -> InitialPrompt {
    InitialPrompt {
        id: PromptId::new(),
        text: text.to_owned(),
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
    let StoreOutcome::Created(created) = store
        .create(CreateSessionRequest {
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: ExecutionDirectory {
                path: workspace.to_owned(),
            },
            prompt: asking("A begins the Session"),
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
    (writer, store, session_id, turn)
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
    let promoted = store.promote(session_id, queued).unwrap();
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
            .turn_start_admissions
            .contains_key(&prompt)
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
