//! Reaching a remote brokered Subagent by its id alone: reading it, sending
//! it more work — steered, resumed or queued — waiting on it, and stopping
//! it, each answered naming its Remote.

use super::*;

/// The structured answer of `tool` called with `arguments`, having checked
/// it was not refused.
async fn answer(client: &mut McpClient, tool: &str, arguments: Value) -> Value {
    let result = client.call_tool(tool, arguments).await;
    assert_ne!(result["isError"], json!(true), "{tool} answers: {result}");
    result["structuredContent"].clone()
}

#[tokio::test]
async fn reading_a_remote_subagent_says_how_it_stands_there_and_names_its_remote() {
    let mut paired = PairedServers::start("remote-delegation-read", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, provider) = working_remote(&mut paired, &mut delegating).await;

    let working = delegating.client.read_subagent(session_id).await;
    assert_eq!(working["origin"], json!(REMOTE), "{working}");
    assert_eq!(working["status"], json!("working"), "{working}");

    write_agent_message(&provider, "Mapped.").await;
    complete(&provider).await;
    steered_reports(&mut delegating.caller_provider).await;
    let settled = delegating.client.read_subagent(session_id).await;
    assert_eq!(settled["origin"], json!(REMOTE), "{settled}");
    assert_eq!(settled["status"], json!("completed"), "{settled}");
    assert_eq!(settled["message"], json!("Mapped."), "{settled}");
    paired.shutdown().await;
}

#[tokio::test]
async fn a_message_to_a_settled_remote_subagent_resumes_it_there_with_a_row_of_its_own() {
    let mut paired = PairedServers::start("remote-delegation-resume", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;
    complete(&provider).await;
    steered_reports(&mut delegating.caller_provider).await;

    let sent = answer(
        &mut delegating.client,
        "send_to_subagent",
        json!({ "id": session_id, "message": "Now map the tests.", "summary": "Map the tests" }),
    )
    .await;
    assert_eq!(sent["delivered"], json!("resumed"), "{sent}");
    let turn = timeout(PROGRESS_DEADLINE, provider.next_turn())
        .await
        .expect("the resume reaches the Subagent's Provider on the Remote");
    assert!(
        turn.prompt().ends_with("Now map the tests."),
        "{}",
        turn.prompt()
    );
    turn.succeed();
    let parent = read_until(
        &paired.peer,
        delegating.caller,
        "the resumed stretch stands a row of its own",
        |snapshot| rows_for(snapshot, session_id).len() == 2,
    )
    .await;
    let Activity::Subagent {
        description,
        status,
        origin,
        ..
    } = rows_for(&parent, session_id)[1]
    else {
        unreachable!()
    };
    assert_eq!(description, "Map the tests");
    assert_eq!(*status, ActivityStatus::Active);
    assert_eq!(origin.as_deref(), Some(REMOTE));

    complete(&provider).await;
    let report = the_subagent_report(&steered_reports(&mut delegating.caller_provider).await);
    assert!(report.contains("on the remote \"studio\""), "{report}");
    read_until(
        &paired.peer,
        delegating.caller,
        "the resumed stretch's row settles",
        |snapshot| {
            latest_row_status(snapshot, session_id).map(|(status, _)| status)
                == Some(ActivityStatus::Completed)
        },
    )
    .await;
    paired.shutdown().await;
}

#[tokio::test]
async fn a_message_queued_behind_a_remote_subagents_work_stands_its_row_once_it_begins_there() {
    let mut paired = PairedServers::start("remote-delegation-queue", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;

    let sent = answer(
        &mut delegating.client,
        "send_to_subagent",
        json!({
            "id": session_id,
            "message": "Then map the tests.",
            "summary": "Map the tests next",
            "delivery": "queue",
        }),
    )
    .await;
    assert_eq!(sent["delivered"], json!("queued"), "{sent}");
    assert_eq!(
        rows_for(
            &read_session(&paired.peer, delegating.caller).await,
            session_id
        )
        .len(),
        1,
        "a queued message stands no row before it begins"
    );

    complete(&provider).await;
    let report = the_subagent_report(&steered_reports(&mut delegating.caller_provider).await);
    assert!(report.contains("queued"), "{report}");
    let turn = timeout(PROGRESS_DEADLINE, provider.next_turn())
        .await
        .expect("the queued message begins a stretch on the Remote");
    assert!(
        turn.prompt().ends_with("Then map the tests."),
        "{}",
        turn.prompt()
    );
    turn.succeed();
    let parent = read_until(
        &paired.peer,
        delegating.caller,
        "the queued message's stretch stands its row as it begins",
        |snapshot| rows_for(snapshot, session_id).len() == 2,
    )
    .await;
    let Activity::Subagent { description, .. } = rows_for(&parent, session_id)[1] else {
        unreachable!()
    };
    assert_eq!(description, "Map the tests next");
    paired.shutdown().await;
}

#[tokio::test]
async fn a_wait_on_a_remote_subagent_answers_once_it_settles_there() {
    let mut paired = PairedServers::start("remote-delegation-wait", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, provider) = working_remote(&mut paired, &mut delegating).await;
    let (waited, ()) = tokio::join!(
        answer(
            &mut delegating.client,
            "wait_subagents",
            json!({ "timeout_seconds": 60 })
        ),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            write_agent_message(&provider, "Mapped.").await;
            complete(&provider).await;
        },
    );
    assert_eq!(waited["timed_out"], json!(false), "{waited}");
    assert_eq!(
        waited["settled"][0]["session_id"],
        json!(session_id),
        "{waited}"
    );
    assert_eq!(waited["settled"][0]["origin"], json!(REMOTE), "{waited}");
    assert_eq!(
        waited["settled"][0]["status"],
        json!("completed"),
        "{waited}"
    );
    paired.shutdown().await;
}

#[tokio::test]
async fn stopping_a_remote_subagent_stops_it_there_and_reports_it_stopped() {
    let mut paired = PairedServers::start("remote-delegation-stop", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;

    let (stopped, ()) = tokio::join!(
        answer(
            &mut delegating.client,
            "stop_subagent",
            json!({ "id": session_id })
        ),
        async {
            timeout(PROGRESS_DEADLINE, provider.next_interrupt())
                .await
                .expect("the stop reaches the Subagent's Provider on the Remote")
                .succeed();
        },
    );
    assert_eq!(stopped["stopped"], json!(true), "{stopped}");
    provider
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;
    let report = the_subagent_report(&steered_reports(&mut delegating.caller_provider).await);
    assert!(report.contains("was stopped"), "{report}");
    read_until(
        &paired.peer,
        delegating.caller,
        "the stopped stretch's row settles interrupted",
        |snapshot| {
            latest_row_status(snapshot, session_id).map(|(status, _)| status)
                == Some(ActivityStatus::Interrupted)
        },
    )
    .await;
    paired.shutdown().await;
}

#[tokio::test]
async fn stopping_a_subagent_here_stops_what_it_delegated_to_a_remote_too() {
    let mut paired = PairedServers::start("remote-delegation-stop-beneath", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let child = delegating
        .client
        .spawn_subagent(json!({
            "provider": "claude",
            "model": "haiku",
            "name": "Planner",
            "description": "Plan the survey",
            "prompt": "Plan the survey.",
        }))
        .await;
    let (mut child_provider, mut child_client) =
        run_spawned_on_broker(&mut paired.peer.provider).await;
    let directory = paired.serving.workspace().to_owned();
    let result = child_client
        .call_tool("spawn_subagent", remote_researcher(&directory))
        .await;
    assert_ne!(result["isError"], json!(true), "{result}");
    let (mut remote_provider, _) = run_spawned(&mut paired.serving.provider).await;

    let (stopped, (), ()) = tokio::join!(
        answer(
            &mut delegating.client,
            "stop_subagent",
            json!({ "id": child })
        ),
        async {
            timeout(PROGRESS_DEADLINE, child_provider.next_interrupt())
                .await
                .expect("the stop reaches the Subagent here")
                .succeed();
        },
        async {
            timeout(PROGRESS_DEADLINE, remote_provider.next_interrupt())
                .await
                .expect("the stop reaches what it delegated on the Remote")
                .succeed();
        },
    );
    assert_eq!(stopped["stopped"], json!(true), "{stopped}");
    paired.shutdown().await;
}

#[tokio::test]
async fn a_message_whose_answer_is_lost_is_sent_again_and_reaches_the_remote_subagent_once() {
    let mut paired = PairedServers::start(
        "remote-delegation-send-again",
        ServerTimings {
            remote_reach_timeout: std::time::Duration::from_millis(500),
            remote_subagent_attempt_interval: std::time::Duration::from_millis(20),
            ..timings()
        },
    )
    .await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;
    complete(&provider).await;
    steered_reports(&mut delegating.caller_provider).await;

    paired.serving.route_mut().lose_answers();
    let (sent, ()) = tokio::join!(
        answer(
            &mut delegating.client,
            "send_to_subagent",
            json!({ "id": session_id, "message": "Now map the tests." }),
        ),
        async {
            let turn = timeout(PROGRESS_DEADLINE, provider.next_turn())
                .await
                .expect("the message reaches the Subagent though its answer is lost");
            turn.succeed();
            paired.serving.route_mut().set_online(true).await;
        },
    );
    assert_eq!(sent["delivered"], json!("resumed"), "{sent}");
    assert!(
        timeout(std::time::Duration::from_millis(300), provider.next_turn())
            .await
            .is_err(),
        "the message sent again reaches the Subagent once"
    );
    read_until(
        &paired.peer,
        delegating.caller,
        "the resumed stretch stands one row",
        |snapshot| rows_for(snapshot, session_id).len() == 2,
    )
    .await;
    paired.shutdown().await;
}

#[tokio::test]
async fn a_message_the_remote_never_answers_is_refused_saying_to_read_the_subagent_first() {
    let mut paired = PairedServers::start(
        "remote-delegation-send-unanswered",
        ServerTimings {
            remote_reach_timeout: std::time::Duration::from_millis(300),
            remote_subagent_attempt_interval: std::time::Duration::from_millis(20),
            ..timings()
        },
    )
    .await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, provider) = working_remote(&mut paired, &mut delegating).await;
    complete(&provider).await;
    steered_reports(&mut delegating.caller_provider).await;
    paired.serving.route_mut().set_online(false).await;

    let refused = delegating
        .client
        .refusal(
            "send_to_subagent",
            json!({ "id": session_id, "message": "Now map the tests." }),
        )
        .await;

    assert!(
        refused.contains("It may or may not have reached the subagent"),
        "{refused}"
    );
    assert!(refused.contains("read_subagent"), "{refused}");
    assert!(refused.contains(&session_id.to_string()), "{refused}");
    paired.shutdown().await;
}

#[tokio::test]
async fn a_remote_renamed_here_names_its_subagents_by_the_new_name() {
    use crate::session_integration::subagent_tree::open_tree;

    let mut paired = PairedServers::start("remote-delegation-renamed", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, _provider) = working_remote(&mut paired, &mut delegating).await;

    let renamed = paired
        .peer
        .ask(
            Method::POST,
            &format!("/v1/pairing/remotes/{REMOTE}/name"),
            Some(&json!({ "name": "atelier" })),
        )
        .await;
    assert!(renamed.status().is_success(), "{:?}", renamed.text().await);

    let descriptor = paired.peer.descriptor();
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let (tree, _) = open_tree(&descriptor, delegating.caller).await;
            if tree.subagents[0].origin.as_deref() == Some("atelier") {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the tree names the remote Subagent by its Remote's new name");
    let read = delegating.client.read_subagent(session_id).await;
    assert_eq!(read["origin"], json!("atelier"), "{read}");
    assert_eq!(read["status"], json!("working"), "{read}");
    paired.shutdown().await;
}

#[tokio::test]
async fn a_message_to_a_working_remote_subagent_steers_its_work_there() {
    let mut paired = PairedServers::start("remote-delegation-steer", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;

    let (sent, ()) = tokio::join!(
        answer(
            &mut delegating.client,
            "send_to_subagent",
            json!({ "id": session_id, "message": "Look at the tests too." }),
        ),
        async {
            let steer = timeout(PROGRESS_DEADLINE, provider.next_steer())
                .await
                .expect("the message steers the Subagent's work on the Remote");
            assert!(
                steer.prompt().ends_with("Look at the tests too."),
                "{}",
                steer.prompt()
            );
            steer.succeed();
        },
    );
    assert_eq!(sent["delivered"], json!("steered"), "{sent}");
    assert_eq!(
        rows_for(
            &read_session(&paired.peer, delegating.caller).await,
            session_id
        )
        .len(),
        1,
        "a steer stands no row of its own"
    );

    write_agent_message(&provider, "Mapped, tests included.").await;
    complete(&provider).await;
    let report = the_subagent_report(&steered_reports(&mut delegating.caller_provider).await);
    assert!(report.contains("Mapped, tests included."), "{report}");
    assert!(report.contains("on the remote \"studio\""), "{report}");
    paired.shutdown().await;
}
