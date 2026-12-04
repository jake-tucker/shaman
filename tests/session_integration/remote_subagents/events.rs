//! `GET /v1/sessions/{session_id}/brokered-events`: the stream the owning
//! Peer follows a remote brokered Subagent by — a snapshot, then each Report,
//! queued Delegation beginning, Questionnaire asked and change to its tree,
//! reading and Interventions, each stamped with a rising sequence number —
//! and which tells a Peer opening it again what it missed meanwhile.

use eventsource_stream::Eventsource;
use futures_util::{Stream, StreamExt};
use shaman::protocol::{
    ActId, BROKERED_SUBAGENT_EVENT, BROKERED_SUBAGENT_SNAPSHOT_EVENT, BrokeredSubagentEvent,
    BrokeredSubagentSnapshotEvent, BrokeredSubagentStatus, Question, QuestionChoice, Questionnaire,
    QuestionnaireId, SequencedBrokeredEvent, SubagentReportOutcome, SubagentStretch,
};

use super::*;

type Events =
    std::pin::Pin<Box<dyn Stream<Item = Result<eventsource_stream::Event, String>> + Send>>;

/// The Subagent `session_id`'s stream as `peer` opens it, past `after_seq`
/// where given, and the snapshot it opens with.
async fn follow(
    peer: &HostedServer,
    session_id: SessionId,
    after_seq: Option<u64>,
) -> (BrokeredSubagentSnapshotEvent, Events) {
    let query = after_seq.map_or_else(String::new, |seq| format!("?after_seq={seq}"));
    let response = peer
        .ask_remote(
            REMOTE,
            Method::GET,
            &format!("/v1/sessions/{session_id}/brokered-events{query}"),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut events: Events = Box::pin(
        response
            .bytes_stream()
            .eventsource()
            .map(|event| event.map_err(|error| error.to_string())),
    );
    let opening = next_event(&mut events).await;
    assert_eq!(opening.event, BROKERED_SUBAGENT_SNAPSHOT_EVENT);
    (
        serde_json::from_str(&opening.data).expect("the stream opens with a snapshot"),
        events,
    )
}

async fn next_event(events: &mut Events) -> eventsource_stream::Event {
    timeout(PROGRESS_DEADLINE, events.next())
        .await
        .expect("the stream says something")
        .expect("the stream stays open")
        .expect("the event reads")
}

/// Events the stream tells until `wanted` holds of one, every one in order,
/// that one last.
async fn events_until(
    events: &mut Events,
    wanted: impl Fn(&BrokeredSubagentEvent) -> bool,
) -> Vec<SequencedBrokeredEvent> {
    let mut told = Vec::new();
    loop {
        let event = next_event(events).await;
        assert_eq!(event.event, BROKERED_SUBAGENT_EVENT);
        let event: SequencedBrokeredEvent =
            serde_json::from_str(&event.data).expect("an event reads");
        let done = wanted(&event.event);
        told.push(event);
        if done {
            return told;
        }
    }
}

#[tokio::test]
async fn the_owning_peer_follows_reports_and_a_queued_delegation_beginning_in_rising_order() {
    let mut paired = PairedServers::start("remote-events", timings()).await;
    let (session_id, mut provider) = working_subagent(&mut paired).await;
    let first_turn = read_session(&paired.serving, session_id).await.turns[0].id;
    let (snapshot, mut events) = follow(&paired.peer, session_id, None).await;
    assert_eq!(snapshot.reading.status, BrokeredSubagentStatus::Working);
    assert_eq!(snapshot.tree.top_level.session_id, session_id);
    assert!(snapshot.buffered_events.is_empty());

    let act = ActId::new();
    delegate(
        &paired.peer,
        session_id,
        &delegation(act, "Then the changelog.", "queue"),
    )
    .await;
    complete(&provider).await;
    let told = events_until(&mut events, |event| {
        matches!(event, BrokeredSubagentEvent::DelegationStarted { .. })
    })
    .await;
    let seqs = told.iter().map(|event| event.seq).collect::<Vec<_>>();
    assert!(
        seqs.windows(2).all(|pair| pair[0] < pair[1]) && seqs[0] > snapshot.seq,
        "each event is stamped later than the last: {seqs:?}"
    );
    let report = told
        .iter()
        .find_map(|event| match &event.event {
            BrokeredSubagentEvent::SubagentReport {
                turn_id,
                outcome,
                stretch,
                left_running,
                ..
            } => Some((
                *turn_id,
                *outcome,
                *stretch,
                left_running.queued_delegations,
            )),
            _ => None,
        })
        .expect("the stretch settling is reported");
    assert_eq!(
        report,
        (
            first_turn,
            SubagentReportOutcome::Completed,
            SubagentStretch::Delegated,
            1
        ),
        "the Report names its Turn, and the Delegation queued behind it"
    );
    let resumed = timeout(PROGRESS_DEADLINE, provider.next_turn())
        .await
        .expect("the queued Delegation begins");
    resumed.succeed();
    let snapshot = read_session(&paired.serving, session_id).await;
    assert_eq!(
        told.last().map(|event| &event.event),
        Some(&BrokeredSubagentEvent::DelegationStarted {
            act_id: act,
            turn_id: snapshot.turns[1].id,
        }),
        "the queued Delegation beginning names the Turn it began"
    );

    drop(events);
    paired.shutdown().await;
}

#[tokio::test]
async fn a_peer_opening_the_stream_again_is_told_what_it_missed() {
    let mut paired = PairedServers::start("remote-events-again", timings()).await;
    let (session_id, provider) = working_subagent(&mut paired).await;
    let (snapshot, events) = follow(&paired.peer, session_id, None).await;
    drop(events);

    complete(&provider).await;
    read_until(
        &paired.serving,
        session_id,
        "its stretch settles",
        |snapshot| snapshot.session.working_since.is_none(),
    )
    .await;
    let (again, again_events) = follow(&paired.peer, session_id, Some(snapshot.seq)).await;
    assert_eq!(again.reading.status, BrokeredSubagentStatus::Completed);
    assert!(
        again.buffered_events.iter().any(|event| matches!(
            event.event,
            BrokeredSubagentEvent::SubagentReport {
                outcome: SubagentReportOutcome::Completed,
                ..
            }
        )),
        "the Report it missed is told as it opens again: {:?}",
        again.buffered_events
    );
    drop(again_events);
    let (past, events) = follow(&paired.peer, session_id, Some(again.seq)).await;
    assert!(past.buffered_events.is_empty(), "and nothing it heard");
    drop(events);

    paired.shutdown().await;
}

#[tokio::test]
async fn a_questionnaire_asked_in_its_tree_is_owed_to_the_peer() {
    let mut paired = PairedServers::start("remote-events-question", timings()).await;
    let (session_id, provider) = working_subagent(&mut paired).await;
    let (_, mut events) = follow(&paired.peer, session_id, None).await;
    let asked = QuestionnaireId::new();

    provider.emit(ProviderEvent::QuestionnaireRequested {
        questionnaire: Questionnaire {
            id: asked,
            questions: vec![Question {
                id: "target".into(),
                title: None,
                text: "Which target?".into(),
                choices: vec![QuestionChoice {
                    id: "local".into(),
                    label: "Local".into(),
                    description: None,
                    recommended: true,
                }],
                multiple: false,
                freeform: true,
                combine_freeform: false,
                secret: false,
                required: true,
            }],
        },
    });
    let told = events_until(&mut events, |event| {
        matches!(event, BrokeredSubagentEvent::QuestionnaireOwed { .. })
    })
    .await;
    let Some(BrokeredSubagentEvent::QuestionnaireOwed {
        asking_session_id,
        questionnaire_id,
        question_summary,
        ..
    }) = told.last().map(|event| &event.event)
    else {
        unreachable!()
    };
    assert_eq!(*asking_session_id, session_id);
    assert_eq!(
        *questionnaire_id,
        Some(asked),
        "it names the Questionnaire asked"
    );
    assert_eq!(question_summary, "Which target?");
    let interventions = events_until(&mut events, |event| {
        matches!(event, BrokeredSubagentEvent::InterventionsChanged { .. })
    })
    .await;
    let Some(BrokeredSubagentEvent::InterventionsChanged { interventions }) =
        interventions.last().map(|event| &event.event)
    else {
        unreachable!()
    };
    assert_eq!(
        interventions.len(),
        1,
        "what waits on the user in its tree is told"
    );
    assert_eq!(interventions[0].session_id, session_id);
    assert_eq!(interventions[0].pending_questionnaires.len(), 1);

    let (other, _) = paired
        .another_peer("remote-events-question", timings())
        .await;
    let refused = other
        .ask_remote(
            REMOTE,
            Method::GET,
            &format!("/v1/sessions/{session_id}/brokered-events"),
            None,
        )
        .await;
    assert_eq!(
        refused_with(refused).await,
        (StatusCode::FORBIDDEN, SessionErrorCode::NotOwningPeer),
        "another Peer follows none of it"
    );
    drop(events);

    other.shutdown().await;
    paired.shutdown().await;
}

#[tokio::test]
async fn the_stream_tells_its_reading_moving_with_nothing_else_to_tell_it() {
    let mut paired = PairedServers::start("remote-events-reading", timings()).await;
    let (session_id, provider) = working_subagent(&mut paired).await;
    let (_, mut events) = follow(&paired.peer, session_id, None).await;

    delegate(
        &paired.peer,
        session_id,
        &delegation(ActId::new(), "Then the changelog.", "queue"),
    )
    .await;
    let told = events_until(&mut events, |event| {
        matches!(
            event,
            BrokeredSubagentEvent::ReadingChanged { reading } if reading.queued_delegations == 1
        )
    })
    .await;
    assert!(
        told.iter()
            .all(|event| !matches!(event.event, BrokeredSubagentEvent::SubagentReport { .. })),
        "a Delegation queued moves the reading alone: {told:?}"
    );

    write_agent_message(&provider, "Halfway there.").await;
    events_until(&mut events, |event| {
        matches!(
            event,
            BrokeredSubagentEvent::ReadingChanged { reading }
                if reading.message.as_deref() == Some("Halfway there.")
        )
    })
    .await;

    drop(events);
    paired.shutdown().await;
}

#[tokio::test]
async fn the_stream_tells_its_tree_growing_and_its_work_ending_with_nothing_more_to_come() {
    use shaman::provider::{ProviderWatchId, ProviderWatchOutcome};

    let mut paired = PairedServers::start("remote-events-tree", timings()).await;
    let session_id = SessionId::new();
    let request = spawn_request(
        session_id,
        SessionId::new(),
        SessionId::new(),
        paired.serving.workspace(),
    );
    let (provider, mut client) = handed_subagent(&mut paired, &request).await;
    let (_, mut events) = follow(&paired.peer, session_id, None).await;

    let child = client.spawn_subagent(local_spawn("reader")).await;
    let (_child_provider, _) = started_on_broker(&mut paired.serving.provider).await;
    let told = events_until(&mut events, |event| {
        matches!(
            event,
            BrokeredSubagentEvent::TreeChanged { update }
                if matches!(
                    &update.change,
                    shaman::protocol::SubagentTreeChange::SubagentSpawned { entry }
                        if entry.session_id == child
                )
        )
    })
    .await;
    assert!(!told.is_empty());

    provider
        .emit_and_wait_until_observed(ProviderEvent::WatchStarted {
            watch_id: ProviderWatchId::new("ci"),
            description: "Watching CI".to_owned(),
        })
        .await;
    complete(&provider).await;
    let report = events_until(&mut events, |event| {
        matches!(event, BrokeredSubagentEvent::SubagentReport { .. })
    })
    .await;
    let Some(BrokeredSubagentEvent::SubagentReport { left_running, .. }) =
        report.last().map(|event| &event.event)
    else {
        unreachable!()
    };
    assert_eq!(left_running.watches, vec!["Watching CI".to_owned()]);
    provider
        .emit_and_wait_until_observed(ProviderEvent::WatchSettled {
            watch_id: ProviderWatchId::new("ci"),
            outcome: ProviderWatchOutcome::Stopped,
            summary: None,
            woke_agent: false,
        })
        .await;
    let ended = events_until(&mut events, |event| {
        matches!(event, BrokeredSubagentEvent::SubagentWorkEnded { .. })
    })
    .await;
    assert!(matches!(
        ended.last().map(|event| &event.event),
        Some(BrokeredSubagentEvent::SubagentWorkEnded {
            ending: shaman::protocol::WorkEnding::WatchesWokeNoOne,
            ..
        })
    ));

    drop(events);
    paired.shutdown().await;
}

#[tokio::test]
async fn the_stream_ends_telling_its_tree_deleted_as_its_peer_deletes_it() {
    let mut paired = PairedServers::start("remote-events-deleted", timings()).await;
    let (session_id, _provider) = working_subagent(&mut paired).await;
    let (snapshot, mut events) = follow(&paired.peer, session_id, None).await;

    let deleted = paired
        .peer
        .ask_remote(
            REMOTE,
            Method::DELETE,
            &format!("/v1/sessions/{session_id}"),
            None,
        )
        .await;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    let told = events_until(&mut events, |event| {
        matches!(
            event,
            BrokeredSubagentEvent::TreeChanged { update }
                if update.change == shaman::protocol::SubagentTreeChange::TreeDeleted
        )
    })
    .await;
    assert!(told.last().is_some_and(|event| event.seq > snapshot.seq));
    let after = timeout(PROGRESS_DEADLINE, events.next())
        .await
        .expect("the stream ends");
    assert!(after.is_none(), "nothing follows its deletion: {after:?}");

    paired.shutdown().await;
}
