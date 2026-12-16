//! A remote brokered Subagent across everything that can come between its
//! Server and the one whose Session spawned it: the parent interrupted or
//! deleted while the Remote does not answer, either Server restarting, a
//! spawn whose answer is lost, and the Pairing ending.

use shaman::protocol::{
    BrokeredSubagentEvent, ClaudePermissionMode, SettingMutation, SubagentTreeChange,
    SubagentTreeRevision, SubagentTreeUpdate,
};

use super::*;
use crate::session_integration::subagent_tree::{changes_until, open_tree};

/// What the delegating Agent is told a Subagent failed with whose Pairing
/// ended, and one its Remote deleted while the Pairing stands.
const PAIRING_ENDED: &str = "the pairing with the remote it worked on ended";
const HELD_NO_LONGER: &str = "the remote it worked on no longer holds it";

/// Reads `session_id` on `server` until it is gone.
pub(super) async fn until_gone(server: &HostedServer, session_id: SessionId, what: &str) {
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
    let parent = read_session(&paired.peer, delegating.caller).await;
    assert_eq!(
        latest_row_status(&parent, session_id).map(|(status, _)| status),
        Some(ActivityStatus::Interrupted),
        "the remote Subagent's row settles interrupted here as the interrupt answers"
    );
    assert_eq!(
        parent.session.working_since, None,
        "and the parent works no longer"
    );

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
    let interrupt = timeout(PROGRESS_DEADLINE, provider.next_interrupt())
        .await
        .expect("the restarted Server stops the remote Subagent it can no longer report");

    // A Client watching the tree has the Subagent followed again while its
    // Remote still says it works: it reads as the restart left it, and
    // sets no one Working.
    let descriptor = paired.peer.descriptor();
    let (_tree, _watching) = open_tree(&descriptor, caller).await;
    until_followed(&paired).await;
    let (tree, _) = open_tree(&descriptor, caller).await;
    assert_eq!(tree.subagents[0].status, ActivityStatus::Failed, "{tree:?}");
    assert_eq!(tree.top_level.working_since, None);
    interrupt.succeed();
    provider
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;
    // Its Remote's report of the stretch it stopped comes before its reading
    // of the Subagent stopped, which the tree then shows.
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let (tree, _) = open_tree(&descriptor, caller).await;
            if tree.subagents[0].status == ActivityStatus::Interrupted {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the watched tree hears the remote Subagent stopped");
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
    assert_eq!(parent.session.working_since, None);
    // The stop's late report woke no one, nor waits for the parent's next
    // Turn.
    assert!(
        next_turns_reports(&mut paired.peer, caller)
            .await
            .is_empty(),
        "a report of work the restart let go of is told no one"
    );
    paired.shutdown().await;
}

#[tokio::test]
async fn a_stop_owed_a_remote_is_owed_it_no_longer_once_the_parents_server_restarts() {
    let mut paired = PairedServers::start("remote-delegation-stop-dropped", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (_session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;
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
    assert!(interrupted.status().is_success());
    drop(delegating);

    paired.peer = paired.peer.restart().await;
    paired.serving.route_mut().set_online(true).await;

    assert!(
        timeout(
            std::time::Duration::from_millis(500),
            provider.next_interrupt()
        )
        .await
        .is_err(),
        "a stop owed before the restart is owed no longer"
    );
    paired.shutdown().await;
}

#[tokio::test]
async fn the_stop_a_restart_owes_a_remote_not_answering_reaches_it_once_it_answers() {
    let mut paired = PairedServers::start("remote-delegation-restart-stop-owed", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (_session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;
    drop(delegating);
    paired.serving.route_mut().set_online(false).await;

    paired.peer = paired.peer.restart().await;
    until_dialled_unanswered(&mut paired).await;
    paired.serving.route_mut().set_online(true).await;

    timeout(PROGRESS_DEADLINE, provider.next_interrupt())
        .await
        .expect("the stop the restart owes reaches the Subagent once its Remote answers")
        .succeed();
    paired.shutdown().await;
}

#[tokio::test]
async fn the_stop_a_restart_owes_a_remote_not_answering_is_owed_it_still_past_another_restart() {
    let mut paired = PairedServers::start("remote-delegation-restart-stop-kept", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (_session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;
    drop(delegating);
    paired.serving.route_mut().set_online(false).await;

    paired.peer = paired.peer.restart().await;
    until_dialled_unanswered(&mut paired).await;
    paired.peer = paired.peer.restart().await;
    paired.serving.route_mut().set_online(true).await;

    timeout(PROGRESS_DEADLINE, provider.next_interrupt())
        .await
        .expect("the stop the first restart owes reaches the Subagent past the second")
        .succeed();
    paired.shutdown().await;
}

/// Waits until the Peer of `paired` has dialled its Remote, offline, several
/// times more: what it asks there has gone unanswered over retry intervals.
async fn until_dialled_unanswered(paired: &mut PairedServers) {
    let route = paired.serving.route_mut();
    let dialled = route.opened_connections();
    route.wait_for_opened_connections(dialled + 3).await;
}

#[tokio::test]
async fn a_remote_revoking_this_server_fails_its_working_subagent_tells_the_parent_and_lets_it_go()
{
    let mut paired = PairedServers::start("remote-delegation-revoked", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, _provider) = working_remote(&mut paired, &mut delegating).await;
    let descriptor = paired.peer.descriptor();
    let (tree, mut updates) = open_tree(&descriptor, delegating.caller).await;
    let mut revision = tree.revision;
    let peer_id = paired
        .serving
        .peers()
        .await
        .into_iter()
        .find(|peer| peer.fingerprint == paired.peer_fingerprint)
        .expect("the Serving Server lists its Peer")
        .id;
    let revoke_path = format!("/v1/pairing/peers/{peer_id}");

    let (waited, revoked) = tokio::join!(
        delegating.client.call_tool(
            "wait_subagents",
            json!({ "ids": [session_id], "timeout_seconds": 600 }),
        ),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            paired.serving.ask(Method::DELETE, &revoke_path, None).await
        },
    );
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    assert_eq!(waited["isError"], json!(true), "{waited}");

    let report = the_subagent_report(&steered_reports(&mut delegating.caller_provider).await);
    assert!(report.contains("failed"), "{report}");
    assert!(
        report.contains(PAIRING_ENDED) && !report.contains(HELD_NO_LONGER),
        "{report}"
    );
    let parent = read_until(
        &paired.peer,
        delegating.caller,
        "the working remote row settles failed as the Remote lets this Server go",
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
                SubagentTreeChange::SubagentRemoved { session_id: removed, .. }
                    if *removed == session_id
            )
        }),
    )
    .await
    .expect("the remote Subagent leaves the parent's tree");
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

/// The answer is lost by the conversation carrying it ending, once the Remote
/// has done what was asked, and the ask made again finds nobody there: neither
/// waits out how long a Remote is given to make a Worktree, which a loaded
/// machine may need all of.
#[tokio::test]
async fn a_spawn_whose_answer_is_lost_is_refused_and_what_it_left_on_the_remote_is_deleted() {
    let mut paired = PairedServers::start(
        "remote-delegation-spawn-lost",
        ServerTimings {
            remote_subagent_attempts: 2,
            remote_subagent_attempt_interval: std::time::Duration::from_millis(20),
            ..timings()
        },
    )
    .await;
    let held = HeldRepository::on(&paired.serving);
    runs_what_it_likes(&paired.peer).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let mut spawn = remote_researcher(&held.repository);
    spawn["worktree"] = json!("map-seams");

    let (refused, start) =
        tokio::join!(delegating.client.refusal("spawn_subagent", spawn), async {
            held.until_holding().await;
            // What the Remote answers from here on is lost on its way back.
            paired.serving.route_mut().lose_answers();
            held.release();
            let start = timeout(PROGRESS_DEADLINE, paired.serving.provider.next_start())
                .await
                .expect("the Remote spawned the Subagent all the same");
            paired.serving.route_mut().set_online(false).await;
            start
        },);
    assert!(
        refused.contains(
            "No subagent was spawned for you: whatever it may have begun there is deleted once \
             it answers."
        ),
        "it may have begun one, so it is told that goes: {refused}"
    );
    let parent = read_session(&paired.peer, delegating.caller).await;
    assert!(
        !parent
            .activities
            .iter()
            .any(|activity| matches!(activity, Activity::Subagent { .. })),
        "a spawn never confirmed stands no row"
    );

    // The Remote is asked to delete it until it says it has.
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
    assert!(
        report.contains(PAIRING_ENDED) && !report.contains(HELD_NO_LONGER),
        "{report}"
    );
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

/// A Subagent its Remote deletes while the Pairing stands is said to be held
/// there no longer, and nothing of the Pairing, whether the deletion is told
/// along the stream or, told while the Remote was not heard, in the snapshot
/// the next one opens with.
#[tokio::test]
async fn a_remote_deleting_its_subagent_alone_is_said_to_hold_it_no_longer_however_it_is_heard() {
    for unheard in [false, true] {
        let mut paired = PairedServers::start("remote-delegation-deleted", timings()).await;
        let mut delegating = delegating(&mut paired.peer).await;
        let (session_id, _provider) = working_remote(&mut paired, &mut delegating).await;
        until_followed(&paired).await;
        if unheard {
            paired.serving.route_mut().set_online(false).await;
            until_dialled_unanswered(&mut paired).await;
        }
        paired
            .serving
            .server()
            .session_event_sink()
            .tell_owning_peer(
                session_id,
                BrokeredSubagentEvent::TreeChanged {
                    update: SubagentTreeUpdate {
                        revision: SubagentTreeRevision(u64::MAX),
                        change: SubagentTreeChange::TreeDeleted,
                    },
                },
            )
            .expect("the Remote says it deleted it");
        if unheard {
            paired.serving.route_mut().set_online(true).await;
        }
        let report = the_subagent_report(&steered_reports(&mut delegating.caller_provider).await);
        assert!(
            report.contains(HELD_NO_LONGER) && !report.contains(PAIRING_ENDED),
            "unheard: {unheard}: {report}"
        );
        paired.shutdown().await;
    }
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

/// Waits until the Peer of `paired` follows something on the Serving
/// Server: its route carries something back in each of several spans a
/// followed stream's keep-alive fills.
async fn until_followed(paired: &PairedServers) {
    timeout(PROGRESS_DEADLINE, async {
        let mut carrying = 0;
        let mut answered = paired.serving.route().answered_bytes();
        while carrying < 3 {
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            let now = paired.serving.route().answered_bytes();
            carrying = if now > answered { carrying + 1 } else { 0 };
            answered = now;
        }
    })
    .await
    .expect("the Peer follows the Serving Server's stream");
}

/// The Reports at the head of the next Turn of `session_id` on `server`,
/// begun by a Prompt the user admits now.
async fn next_turns_reports(server: &mut HostedServer, session_id: SessionId) -> Vec<Report> {
    let admitted = server
        .ask(
            Method::POST,
            &format!("/v1/sessions/{session_id}/prompts"),
            Some(&json!({
                "prompt": {
                    "id": PromptId::new(),
                    "text": "Carry on",
                    "skill_invocations": [],
                    "attachments": [],
                },
                "delivery": "queue",
            })),
        )
        .await;
    assert!(
        admitted.status().is_success(),
        "{:?}",
        admitted.text().await
    );
    let start = timeout(PROGRESS_DEADLINE, server.provider.next_start())
        .await
        .expect("the Prompt starts the parent's Provider again");
    let mut session = start.succeed(AgentIdentity {
        agent: AgentId::new("claude-agent"),
        selection: claude("opus"),
    });
    let turn = timeout(PROGRESS_DEADLINE, session.next_turn())
        .await
        .expect("the Prompt begins a Turn");
    let reports = turn.reports().to_vec();
    turn.succeed();
    reports
}

/// Has the Agents of `server` run what they like, as one must for a filter a
/// Repository names to be run for it.
async fn runs_what_it_likes(server: &HostedServer) {
    server
        .mutate_setting(SettingMutation::ProviderClaudePermissionMode {
            value: Some(ClaudePermissionMode::BypassPermissions),
        })
        .await;
}

/// A Repository on a Serving Server whose checkout of one file holds — once
/// it says it holds — until the test releases it, so a spawn there naming a
/// Worktree is answered only then. Its filter runs a script whose paths are
/// quoted whatever they hold.
struct HeldRepository {
    repository: std::path::PathBuf,
    holding: std::path::PathBuf,
    release: std::path::PathBuf,
}

impl HeldRepository {
    fn on(server: &HostedServer) -> Self {
        use crate::session_integration::repositories::git;

        let root = server.workspace().join("held ' place");
        let held = Self {
            repository: root.join("atlas"),
            holding: root.join("holding"),
            release: root.join("release"),
        };
        std::fs::create_dir_all(&held.repository).expect("create a Repository");
        git(&held.repository, &["init", "-b", "main"]);
        std::fs::write(
            held.repository.join(".gitattributes"),
            "held.txt filter=held\n",
        )
        .expect("write the attributes");
        std::fs::write(held.repository.join("held.txt"), "held\n").expect("write the held file");
        git(&held.repository, &["add", "."]);
        git(
            &held.repository,
            &["-c", "commit.gpgsign=false", "commit", "-m", "initial"],
        );
        let script = root.join("hold.sh");
        std::fs::write(
            &script,
            format!(
                "touch {}\nwhile [ ! -f {} ]; do sleep 0.05; done\ncat\n",
                shell_quoted(&held.holding),
                shell_quoted(&held.release)
            ),
        )
        .expect("write the filter");
        git(
            &held.repository,
            &[
                "config",
                "filter.held.smudge",
                &format!("sh {}", shell_quoted(&script)),
            ],
        );
        held
    }

    /// Waits until a checkout holds.
    async fn until_holding(&self) {
        timeout(PROGRESS_DEADLINE, async {
            while !self.holding.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the spawn reaches the Remote");
    }

    fn release(&self) {
        std::fs::write(&self.release, "").expect("release the held checkout");
    }
}

/// `path` as a POSIX shell reads it whole, whatever it holds: in single
/// quotes, each one within closed, escaped and opened again.
fn shell_quoted(path: &std::path::Path) -> String {
    let posix = path.to_string_lossy().replace('\\', "/");
    format!("'{}'", posix.replace('\'', "'\\''"))
}

#[tokio::test]
async fn a_spawn_whose_first_answer_is_lost_is_asked_again_and_spawns_once() {
    let mut paired = PairedServers::start(
        "remote-delegation-spawn-again",
        ServerTimings {
            remote_subagent_attempt_interval: std::time::Duration::from_millis(100),
            ..timings()
        },
    )
    .await;
    let held = HeldRepository::on(&paired.serving);
    runs_what_it_likes(&paired.peer).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let mut spawn = remote_researcher(&held.repository);
    spawn["worktree"] = json!("map-seams");

    let (answered, mut spawned) = tokio::join!(
        delegating.client.call_tool("spawn_subagent", spawn),
        async {
            held.until_holding().await;
            // The Remote's answer to the first ask is lost, and the
            // conversation it was on ended once the Remote has spawned; its
            // answers come back again from then on.
            paired.serving.route_mut().lose_answers();
            held.release();
            let start = timeout(PROGRESS_DEADLINE, paired.serving.provider.next_start())
                .await
                .expect("the Remote spawns the Subagent");
            paired.serving.route_mut().cut_opened_after(0);
            paired.serving.route_mut().set_online(true).await;
            start.succeed(AgentIdentity {
                agent: AgentId::new("claude-agent"),
                selection: claude("haiku"),
            })
        },
    );
    assert_ne!(answered["isError"], json!(true), "{answered}");
    assert_eq!(answered["structuredContent"]["origin"], json!(REMOTE));
    timeout(PROGRESS_DEADLINE, spawned.next_turn())
        .await
        .expect("its Delegation reaches it")
        .succeed();
    assert!(
        timeout(
            std::time::Duration::from_millis(300),
            paired.serving.provider.next_start()
        )
        .await
        .is_err(),
        "the spawn asked again spawns nothing more"
    );
    paired.shutdown().await;
}

#[tokio::test]
async fn inactivity_is_still_reported_across_repeated_reconnects() {
    use std::time::Duration;
    let mut paired = PairedServers::start(
        "remote-inactivity-reconnect",
        timings().with_subagent_inactivity_second(Duration::from_millis(3)),
    )
    .await;
    let mut parent = delegating(&mut paired.peer).await;
    let (id, provider) = working_remote(&mut paired, &mut parent).await;
    write_agent_message(&provider, "Starting tests").await;
    let reading = parent.client.read_subagent(id).await;
    assert_eq!(reading["progress"]["output"], "Starting tests");
    let caller = parent.caller;
    // Keep taking the link down and back up faster than a full interval.
    // A timer that restarts on reconnect never reaches the provider here.
    let reports = tokio::select! {
        reports = steered_reports(&mut parent.caller_provider) => reports,
        () = async {
            loop {
                paired.serving.route_mut().set_online(false).await;
                tree_until(&paired.peer, caller, "contact is lost", |tree| tree.subagents.iter().any(|entry| entry.unanswered)).await;
                paired.serving.route_mut().set_online(true).await;
                tree_until(&paired.peer, caller, "the stream resumes", |tree| tree.subagents.iter().any(|entry| !entry.unanswered)).await;
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
        } => unreachable!(),
    };
    assert!(
        matches!(reports.as_slice(), [Report::SubagentInactivity {subagent, ..}] if *subagent == id),
        "{reports:?}"
    );
    paired.serving.route_mut().set_online(false).await;
    tree_until(&paired.peer, caller, "contact is lost again", |tree| {
        tree.subagents.iter().any(|entry| entry.unanswered)
    })
    .await;
    let notice = steered_reports(&mut parent.caller_provider).await;
    let words = notice[0].to_string();
    assert!(
        words.contains("Remote unreachable for") && words.contains("Progress is unknown"),
        "{words}"
    );
    assert!(!words.contains("Starting tests"));
    let reading = parent.client.read_subagent(id).await;
    assert_eq!(reading["progress"]["unknown"], true);
    assert!(reading["progress"]["unreachable_ms"].is_u64());

    complete(&provider).await;
    paired.serving.route_mut().set_online(true).await;
    let settled = steered_reports(&mut parent.caller_provider).await;
    assert_eq!(as_subagent(&settled[0]).subagent, id);
    paired.shutdown().await;
}
