//! A Sidekick's act on a Remote whose answer never came back whole may have
//! been done all the same, so it is held, in memory, as not yet confirmed:
//! the Sidekick is told which Session to read, and a read of that Session's
//! tree on the Remote finding the act done confirms it, so the Sidekick is
//! owed what came of it as of any act the Remote answered.

use shaman::protocol::QuestionnaireId;

use super::*;
use crate::session_integration::broker::sidekick::answering::{ask, stood, where_to_run};
use crate::session_integration::broker::sidekick_acts::refused;
use crate::support::provider::QuestionnaireDelivery;

/// How the Sidekick's own Server runs in these tests: trying a Remote that
/// does not answer again soon, and reading what is owed there soon after it
/// moves.
fn timings() -> ServerTimings {
    ServerTimings::default()
        .with_remote_retry_interval(Duration::from_millis(50))
        // Long enough that a Remote read under a loaded test run is never
        // taken for one not answering; nothing here waits it out.
        .with_remote_reach_timeout(Duration::from_secs(5))
        .with_remote_report_reads(Duration::from_millis(10), Duration::from_millis(100))
}

/// Steers of the Sidekick's working Turn, each taken, until the Reports
/// they carry tell of a settled Turn of every one of `sessions` on the
/// Remote: so each act that set it going was confirmed.
async fn told_of_settling(provider: &mut ControlledProviderSession, sessions: &[SessionId]) {
    let mut told = Vec::new();
    let found = timeout(PROGRESS_DEADLINE, async {
        while !sessions.iter().all(|session_id| {
            told.iter().any(|report: &String| {
                report.contains(&format!("Its session_id is {session_id}"))
                    && report.contains("has settled its Turn")
            })
        }) {
            let steer = provider.next_steer().await;
            told.extend(steer.reports().iter().map(ToString::to_string));
            steer.succeed();
        }
    })
    .await;
    assert!(
        found.is_ok(),
        "the Sidekick is told of a settled Turn of each of {sessions:?}: {told:#?}"
    );
}

/// An Answer the Remote took whose answer was lost is named to the Sidekick
/// by the Session to read, and is confirmed once a read of the Remote finds
/// it delivered: the Turn it went on in, settling there after, is reported
/// to the Sidekick, and the Questionnaire was answered there once.
#[tokio::test]
async fn an_answer_whose_answer_was_lost_is_confirmed_once_a_read_finds_it_delivered() {
    let mut remote = Serving::start("sidekick-remote-unconfirmed-answer").await;
    let mut own = OwnServer::start("sidekick-remote-unconfirmed-answer", timings()).await;
    pair(&own.descriptor(), &remote, REMOTE).await;
    let there = tempfile::tempdir().expect("create a Workspace on the Remote");
    let (_sidekick_id, sidekick, mut sidekick_provider) =
        start_sidekick(&own.descriptor(), &mut own.claude).await;
    let (asking, mut asking_provider) = started_session(
        &remote.descriptor(),
        &mut remote.provider,
        there.path(),
        "Run the tests.",
    )
    .await;
    let questionnaire = where_to_run();
    ask(
        &remote.descriptor(),
        asking,
        &asking_provider,
        &questionnaire,
    )
    .await;
    let (_sidekick, refusal) = answer_lost(
        &mut remote,
        sidekick,
        asking,
        &mut asking_provider,
        &questionnaire,
    )
    .await;
    assert!(
        refusal.contains(&format!(
            "It may have been done there all the same: read the Session with read_session, \
             \"session_id\": \"{asking}\" and \"origin\": \"{REMOTE}\""
        )),
        "the Answer is never denied, and the Session to read is named: {refusal}"
    );

    remote.route.set_online(true).await;
    complete_turn(&remote.descriptor(), asking, &asking_provider).await;
    told_of_settling(&mut sidekick_provider, &[asking]).await;
    assert_eq!(
        stood(
            &read_session(&remote.descriptor(), asking).await,
            questionnaire.id
        )
        .map(|(outcome, ..)| outcome),
        Some(shaman::protocol::QuestionnaireOutcome::Answered),
        "it was answered there, once"
    );

    own.server.shutdown().await.expect("stop the own Server");
    remote.shutdown().await;
}

/// Has the Sidekick `sidekick` answer the Questionnaire `id` of the Remote's
/// Session `asking`, answering the Sidekick and its refusal.
fn answer_in_background(
    mut sidekick: McpClient,
    asking: SessionId,
    id: QuestionnaireId,
) -> tokio::task::JoinHandle<(McpClient, String)> {
    tokio::spawn(async move {
        let refusal = refused(
            &mut sidekick,
            "answer_questionnaire",
            json!({
                "session_id": asking,
                "origin": REMOTE,
                "questionnaire_id": id,
                "answers": [{ "choices": ["staging"] }, {}],
            }),
        )
        .await;
        (sidekick, refusal)
    })
}

/// The Answer reaching the Remote's Agent, held there undelivered.
async fn delivered(asking_provider: &mut ControlledProviderSession) -> QuestionnaireDelivery {
    timeout(
        PROGRESS_DEADLINE,
        asking_provider.next_questionnaire_delivery(),
    )
    .await
    .expect("the Answer reaches the Remote's Agent")
}

/// Has the Sidekick `sidekick` answer `questionnaire`, waiting in the Remote's
/// Session `asking`, and the Answer reach the Remote's Agent, whose answer is
/// lost on the way back as the route to the Remote goes offline: answers the
/// Sidekick and its refusal.
async fn answer_lost(
    remote: &mut Serving,
    sidekick: McpClient,
    asking: SessionId,
    asking_provider: &mut ControlledProviderSession,
    questionnaire: &shaman::protocol::Questionnaire,
) -> (McpClient, String) {
    asking_provider.gate_questionnaire_deliveries();
    let answering = answer_in_background(sidekick, asking, questionnaire.id);
    let delivery = delivered(asking_provider).await;
    remote.route.set_online(false).await;
    delivery.succeed();
    asking_provider.ungate_questionnaire_deliveries();
    answering.await.expect("the Tool answers")
}

/// Second review, item 2: acts whose answers never came back, in two
/// Sessions heading trees of their own on one Remote, are each judged by a
/// reading of their own tree alone. A reading of one tree shows nothing of
/// the other, so it never finds the other's act was never done: each is
/// confirmed once its own tree shows it, and the Sidekick is told of the
/// Turn each went on in.
#[tokio::test]
async fn an_unknown_act_is_judged_only_by_a_reading_of_its_own_tree() {
    let mut remote = Serving::start("sidekick-remote-unconfirmed-trees").await;
    let mut own = OwnServer::start("sidekick-remote-unconfirmed-trees", timings()).await;
    pair(&own.descriptor(), &remote, REMOTE).await;
    let there = tempfile::tempdir().expect("create a Workspace on the Remote");
    let (_sidekick_id, sidekick, mut sidekick_provider) =
        start_sidekick(&own.descriptor(), &mut own.claude).await;
    let mut asked = Vec::new();
    for title in ["Run the tests.", "Run the linters."] {
        let (asking, asking_provider) = started_session(
            &remote.descriptor(),
            &mut remote.provider,
            there.path(),
            title,
        )
        .await;
        let questionnaire = where_to_run();
        ask(
            &remote.descriptor(),
            asking,
            &asking_provider,
            &questionnaire,
        )
        .await;
        asked.push((asking, asking_provider, questionnaire));
    }

    // Both answers are lost to the one outage: with an outage each, the first
    // act might be confirmed between them, and the Reports then owed of it
    // given up as the Remote stops answering again.
    let mut answering = Vec::new();
    let mut deliveries = Vec::new();
    for (asking, asking_provider, questionnaire) in &mut asked {
        asking_provider.gate_questionnaire_deliveries();
        answering.push(answer_in_background(
            sidekick.clone(),
            *asking,
            questionnaire.id,
        ));
        deliveries.push(delivered(asking_provider).await);
    }
    remote.route.set_online(false).await;
    for delivery in deliveries {
        delivery.succeed();
    }
    for answering in answering {
        let (_, refusal) = answering.await.expect("the Tool answers");
        assert!(
            refusal.contains("It may have been done there all the same"),
            "{refusal}"
        );
    }
    remote.route.set_online(true).await;

    for (asking, asking_provider, _) in &asked {
        complete_turn(&remote.descriptor(), *asking, asking_provider).await;
    }
    let sessions = asked.iter().map(|(asking, ..)| *asking).collect::<Vec<_>>();
    told_of_settling(&mut sidekick_provider, &sessions).await;
    drop(sidekick);

    own.server.shutdown().await.expect("stop the own Server");
    remote.shutdown().await;
}

/// An act whose answer never came back is confirmed by the Sidekick's own
/// read of its Session, as the refusal promised — the read taking only the
/// slice it asked for, and an outline of the Session's tree, which holds
/// nothing anyone wrote, judging the act — though nothing else keeps the
/// Remote in view meanwhile: the Turn it went on in, settled there before
/// the read, is reported to the Sidekick.
#[tokio::test]
async fn a_read_of_its_session_alone_confirms_an_act_whose_answer_was_lost() {
    let mut remote = Serving::start("sidekick-remote-unconfirmed-read").await;
    let hour = Duration::from_secs(60 * 60);
    let mut own = OwnServer::start(
        "sidekick-remote-unconfirmed-read",
        ServerTimings::default()
            .with_remote_reach_timeout(Duration::from_secs(2))
            .with_remote_retry_interval(hour)
            .with_remote_report_reads(hour, hour),
    )
    .await;
    pair(&own.descriptor(), &remote, REMOTE).await;
    let there = tempfile::tempdir().expect("create a Workspace on the Remote");
    let (_sidekick_id, sidekick, mut sidekick_provider) =
        start_sidekick(&own.descriptor(), &mut own.claude).await;
    let (asking, mut asking_provider) = started_session(
        &remote.descriptor(),
        &mut remote.provider,
        there.path(),
        "Run the tests.",
    )
    .await;
    let questionnaire = where_to_run();
    ask(
        &remote.descriptor(),
        asking,
        &asking_provider,
        &questionnaire,
    )
    .await;
    let (mut sidekick, refusal) = answer_lost(
        &mut remote,
        sidekick,
        asking,
        &mut asking_provider,
        &questionnaire,
    )
    .await;
    assert!(
        refusal.contains("read the Session with read_session"),
        "{refusal}"
    );
    // The Turn the Answer went on in settles there before anything of it is
    // read.
    complete_turn(&remote.descriptor(), asking, &asking_provider).await;
    remote.route.set_online(true).await;
    assert!(
        sidekick_provider.try_next_steer().is_none(),
        "an act whose outcome is unknown owes nothing yet"
    );

    let read = answered(
        &mut sidekick,
        "read_session",
        json!({ "session_id": asking, "origin": REMOTE, "detail": "activities" }),
    )
    .await;
    assert!(
        read["transcript"]
            .as_str()
            .is_some_and(|transcript| transcript.contains("answered by a Sidekick on this server")),
        "the read shows the Answer given there: {read}"
    );
    told_of_settling(&mut sidekick_provider, &[asking]).await;

    own.server.shutdown().await.expect("stop the own Server");
    remote.shutdown().await;
}
