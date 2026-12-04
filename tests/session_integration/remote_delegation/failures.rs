//! A remote brokered Subagent across everything that can come between its
//! Server and the one whose Session spawned it: the parent interrupted or
//! deleted while the Remote does not answer, either Server restarting, a
//! spawn whose answer is lost, and the Pairing ending.

use shaman::protocol::SubagentTreeChange;

use super::*;
use crate::session_integration::subagent_tree::{changes_until, open_tree};

/// Reads `session_id` on `server` until it is gone.
async fn until_gone(server: &HostedServer, session_id: SessionId, what: &str) {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let response = server
                .ask(Method::GET, &format!("/v1/sessions/{session_id}"), None)
                .await;
            if response.status() == StatusCode::NOT_FOUND {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

#[tokio::test]
async fn interrupting_the_parent_while_the_remote_is_unheard_stops_it_here_at_once_and_there_later()
{
    let mut paired = PairedServers::start("remote-delegation-interrupt-unheard", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;
    paired.serving.route_mut().set_online(false).await;

    let interrupt_path = format!("/v1/sessions/{}/interrupt", delegating.caller);
    let (interrupted, ()) = tokio::join!(
        paired.peer.ask(Method::POST, &interrupt_path, None),
        async {
            timeout(
                PROGRESS_DEADLINE,
                delegating.caller_provider.next_interrupt(),
            )
            .await
            .expect("the interrupt reaches the parent's own Provider")
            .succeed();
            delegating
                .caller_provider
                .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
                .await;
        },
    );
    assert!(
        interrupted.status().is_success(),
        "{:?}",
        interrupted.text().await
    );
    read_until(
        &paired.peer,
        delegating.caller,
        "the remote Subagent's row settles interrupted here at once",
        |snapshot| {
            latest_row_status(snapshot, session_id).map(|(status, _)| status)
                == Some(ActivityStatus::Interrupted)
        },
    )
    .await;

    paired.serving.route_mut().set_online(true).await;
    timeout(PROGRESS_DEADLINE, provider.next_interrupt())
        .await
        .expect("the stop owed reaches the Subagent once its Remote answers")
        .succeed();
    provider
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;
    assert!(
        timeout(
            std::time::Duration::from_millis(400),
            delegating.caller_provider.next_turn()
        )
        .await
        .is_err(),
        "a stretch an interrupt from above stopped is reported to no one"
    );
    paired.shutdown().await;
}

#[tokio::test]
async fn a_restart_of_the_parents_server_fails_the_open_remote_row_and_stops_the_subagent_there() {
    let mut paired = PairedServers::start("remote-delegation-restart-here", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;
    let caller = delegating.caller;
    drop(delegating);

    paired.peer = paired.peer.restart().await;

    timeout(PROGRESS_DEADLINE, provider.next_interrupt())
        .await
        .expect("the restarted Server stops the remote Subagent it can no longer report")
        .succeed();
    let parent = read_until(
        &paired.peer,
        caller,
        "the open remote row settles failed after the restart",
        |snapshot| {
            latest_row_status(snapshot, session_id).map(|(status, _)| status)
                == Some(ActivityStatus::Failed)
        },
    )
    .await;
    assert_eq!(
        latest_row_status(&parent, session_id).and_then(|(_, duration)| duration),
        None,
        "with no duration (ADR 0029)"
    );
    paired.shutdown().await;
}

#[tokio::test]
async fn a_restart_of_the_remote_fails_the_stretch_it_never_reported_and_the_parent_is_told() {
    let mut paired = PairedServers::start("remote-delegation-restart-there", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, provider) = working_remote(&mut paired, &mut delegating).await;
    drop(provider);

    paired.serving = paired.serving.restart().await;

    let report = the_subagent_report(&steered_reports(&mut delegating.caller_provider).await);
    assert!(report.contains("failed"), "{report}");
    assert!(report.contains("on the remote \"studio\""), "{report}");
    let parent = read_until(
        &paired.peer,
        delegating.caller,
        "the stretch the Remote's restart failed settles failed here",
        |snapshot| {
            latest_row_status(snapshot, session_id).map(|(status, _)| status)
                == Some(ActivityStatus::Failed)
        },
    )
    .await;
    assert_eq!(
        latest_row_status(&parent, session_id).and_then(|(_, duration)| duration),
        None
    );
    paired.shutdown().await;
}

#[tokio::test]
async fn deleting_the_parent_while_the_remote_is_unheard_deletes_the_subagent_there_once_it_answers()
 {
    let mut paired = PairedServers::start("remote-delegation-delete-unheard", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, provider) = working_remote(&mut paired, &mut delegating).await;
    complete(&provider).await;
    steered_reports(&mut delegating.caller_provider).await;
    complete(&delegating.caller_provider).await;
    read_until(
        &paired.peer,
        delegating.caller,
        "nothing works in the parent's tree",
        |snapshot| snapshot.session.working_since.is_none(),
    )
    .await;

    paired.serving.route_mut().set_online(false).await;
    let deleted = paired
        .peer
        .ask(
            Method::DELETE,
            &format!("/v1/sessions/{}", delegating.caller),
            None,
        )
        .await;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(
        paired
            .serving
            .ask(Method::GET, &format!("/v1/sessions/{session_id}"), None)
            .await
            .status(),
        StatusCode::OK,
        "the Remote not answering still holds it"
    );

    paired.serving.route_mut().set_online(true).await;
    until_gone(
        &paired.serving,
        session_id,
        "the deletion owed reaches the Remote once it answers",
    )
    .await;
    paired.shutdown().await;
}

#[tokio::test]
async fn a_spawn_whose_answer_is_lost_is_refused_and_what_it_left_on_the_remote_is_deleted() {
    use crate::session_integration::repositories::git;

    let mut paired = PairedServers::start(
        "remote-delegation-spawn-lost",
        ServerTimings {
            remote_worktree_timeout: std::time::Duration::from_millis(1_500),
            remote_reach_timeout: std::time::Duration::from_millis(500),
            remote_subagent_attempts: 2,
            remote_subagent_attempt_interval: std::time::Duration::from_millis(20),
            ..timings()
        },
    )
    .await;
    // The Remote's Repository checks out a file through a filter that says
    // it holds and then holds until the test releases it, so a spawn naming
    // a Worktree there is answered only then.
    let repository = paired.serving.workspace().join("atlas");
    let holding = paired.serving.workspace().join("holding");
    let release = paired.serving.workspace().join("release");
    std::fs::create_dir_all(&repository).expect("create a Repository");
    git(&repository, &["init", "-b", "main"]);
    std::fs::write(repository.join(".gitattributes"), "held.txt filter=held\n")
        .expect("write the attributes");
    std::fs::write(repository.join("held.txt"), "held\n").expect("write the held file");
    git(&repository, &["add", "."]);
    git(
        &repository,
        &["-c", "commit.gpgsign=false", "commit", "-m", "initial"],
    );
    let posix = |path: &std::path::Path| path.to_string_lossy().replace('\\', "/");
    git(
        &repository,
        &[
            "config",
            "filter.held.smudge",
            &format!(
                "sh -c 'touch \"{}\"; while [ ! -f \"{}\" ]; do sleep 0.05; done; cat'",
                posix(&holding),
                posix(&release)
            ),
        ],
    );
    let mut delegating = delegating(&mut paired.peer).await;
    let mut spawn = remote_researcher(&repository);
    spawn["worktree"] = json!("map-seams");

    let (refused, ()) = tokio::join!(delegating.client.refusal("spawn_subagent", spawn), async {
        timeout(PROGRESS_DEADLINE, async {
            while !holding.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the spawn reaches the Remote");
        // What the Remote answers from here on is lost on its way back.
        paired.serving.route_mut().lose_answers();
        std::fs::write(&release, "").expect("release the held checkout");
    },);
    assert!(refused.contains("No subagent was spawned"), "{refused}");
    let parent = read_session(&paired.peer, delegating.caller).await;
    assert!(
        !parent
            .activities
            .iter()
            .any(|activity| matches!(activity, Activity::Subagent { .. })),
        "a spawn never confirmed stands no row"
    );

    // The Remote spawned it all the same, and is asked to delete it until it
    // says it has.
    let start = timeout(PROGRESS_DEADLINE, paired.serving.provider.next_start())
        .await
        .expect("the Remote spawned the Subagent all the same");
    let mut spawned = start.succeed(AgentIdentity {
        agent: AgentId::new("claude-agent"),
        selection: claude("haiku"),
    });
    // Once its answers come back again, the Remote is asked to delete it.
    paired.serving.route_mut().set_online(true).await;
    timeout(PROGRESS_DEADLINE, spawned.next_shutdown())
        .await
        .expect("what the Remote spawned for a refused spawn is deleted there");
    paired.shutdown().await;
}

#[tokio::test]
async fn removing_the_remote_fails_its_working_subagent_tells_the_parent_and_lets_it_go() {
    let mut paired = PairedServers::start("remote-delegation-unpaired", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, _provider) = working_remote(&mut paired, &mut delegating).await;
    let descriptor = paired.peer.descriptor();
    let (tree, mut updates) = open_tree(&descriptor, delegating.caller).await;
    let mut revision = tree.revision;

    let removed = paired
        .peer
        .ask(
            Method::DELETE,
            &format!("/v1/pairing/remotes/{REMOTE}"),
            None,
        )
        .await;
    assert!(removed.status().is_success(), "{:?}", removed.text().await);

    let report = the_subagent_report(&steered_reports(&mut delegating.caller_provider).await);
    assert!(report.contains("failed"), "{report}");
    assert!(report.contains("pairing"), "{report}");
    let parent = read_until(
        &paired.peer,
        delegating.caller,
        "the working remote row settles failed as the Pairing ends",
        |snapshot| {
            latest_row_status(snapshot, session_id).map(|(status, _)| status)
                == Some(ActivityStatus::Failed)
        },
    )
    .await;
    assert_eq!(
        latest_row_status(&parent, session_id).and_then(|(_, duration)| duration),
        None
    );
    timeout(
        PROGRESS_DEADLINE,
        changes_until(&mut updates, &mut revision, |change| {
            matches!(
                change,
                SubagentTreeChange::SubagentRemoved { session_id: removed, origin }
                    if *removed == session_id && origin.as_deref() == Some(REMOTE)
            )
        }),
    )
    .await
    .expect("the remote Subagent leaves the parent's tree");
    let refused = delegating
        .client
        .refusal("read_subagent", json!({ "id": session_id }))
        .await;
    assert!(refused.contains(&session_id.to_string()), "{refused}");
    paired.shutdown().await;
}

#[tokio::test]
async fn a_wait_on_a_remote_subagent_is_refused_at_once_as_its_pairing_ends() {
    let mut paired = PairedServers::start("remote-delegation-unpaired-wait", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, _provider) = working_remote(&mut paired, &mut delegating).await;
    let remove_path = format!("/v1/pairing/remotes/{REMOTE}");

    let (waited, removed) = tokio::join!(
        delegating.client.call_tool(
            "wait_subagents",
            json!({ "ids": [session_id], "timeout_seconds": 600 }),
        ),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            paired.peer.ask(Method::DELETE, &remove_path, None).await
        },
    );
    assert!(removed.status().is_success());
    assert_eq!(waited["isError"], json!(true), "{waited}");
    let refused = waited["content"][0]["text"].as_str().unwrap_or_default();
    assert!(refused.contains("pairing"), "{refused}");
    paired.shutdown().await;
}

#[tokio::test]
async fn the_parents_tree_still_names_its_remote_subagent_after_the_parents_server_restarts() {
    let mut paired = PairedServers::start("remote-delegation-restart-tree", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;
    let caller = delegating.caller;
    drop(delegating);

    paired.peer = paired.peer.restart().await;
    timeout(PROGRESS_DEADLINE, provider.next_interrupt())
        .await
        .expect("the restarted Server stops the remote Subagent")
        .succeed();
    provider
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;

    let descriptor = paired.peer.descriptor();
    let (tree, _) = open_tree(&descriptor, caller).await;
    let [entry] = tree.subagents.as_slice() else {
        panic!("one entry: {:?}", tree.subagents);
    };
    assert_eq!(entry.session_id, session_id);
    assert_eq!(entry.origin.as_deref(), Some(REMOTE));
    assert_eq!(entry.name, "Researcher");
    paired.shutdown().await;
}
