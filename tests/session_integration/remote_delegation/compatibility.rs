//! A remote brokered Subagent across Servers on other releases (ADR-0078):
//! where one side is older than the other still speaks, a spawn there is
//! refused in words naming the side to update, the Pairing stands on both
//! sides, and updating that side heals it with no second ceremony; and a
//! Remote newer than this Server, at or above its floor, is worked with on
//! every route a remote Subagent is driven by, what it tells of a kind this
//! build does not know passed over while the rest lands.

use shaman::protocol::{
    BrokeredSubagentEvent, ClaudePermissionMode, PROTOCOL_FLOOR, PROTOCOL_VERSION, RemoteHealth,
    RemoteStatus, SubagentTreeChange, SubagentTreeRevision, SubagentTreeUpdate,
};
use shaman::server::PairingProtocol;

use super::posture::{claude_posture, pin, remote_posture_becomes};
use super::*;

/// A side too old for this build to work with.
const OLDER: PairingProtocol = PairingProtocol {
    version: PROTOCOL_FLOOR - 1,
    floor: PROTOCOL_FLOOR - 1,
};

/// A side newer than this build that still works with it.
const NEWER_SPEAKING: PairingProtocol = PairingProtocol {
    version: PROTOCOL_VERSION + 1,
    floor: PROTOCOL_FLOOR,
};

/// Whether `words` say neither "version" nor "floor".
fn plain(words: &str) -> bool {
    let words = words.to_lowercase();
    !words.contains("version") && !words.contains("floor")
}

/// That `refused`, a spawn refused before anything was asked of the remote,
/// names it in lowercase and says nothing was spawned, and nothing of
/// deleting what it began.
fn assert_never_asked(refused: &str) {
    assert!(
        refused.starts_with(&format!("The remote `{REMOTE}` ")),
        "{refused}"
    );
    assert!(refused.ends_with("Nothing was spawned."), "{refused}");
    assert!(!refused.contains("deleted"), "{refused}");
}

/// The Peer's probe of the Serving Server, as its Client asks it.
async fn probe(paired: &PairedServers) -> RemoteHealth {
    let probed = paired
        .peer
        .ask(
            Method::POST,
            &format!("/v1/pairing/remotes/{REMOTE}/health"),
            None,
        )
        .await;
    assert_eq!(probed.status(), StatusCode::OK);
    probed.json().await.expect("decode the probe")
}

/// Probes the Serving Server from the Peer until it reads `status`.
async fn probed_until(paired: &PairedServers, status: RemoteStatus) -> RemoteHealth {
    asked_until(
        &format!("the Remote reads {status:?}"),
        async || probe(paired).await,
        |health| health.status == status,
    )
    .await
}

/// That the Pairing stands on both sides: the Peer still holds the Remote,
/// and the Serving Server still lists one Peer, behind or not as `behind`.
async fn the_pairing_stands(paired: &PairedServers, behind: bool) {
    the_remote(paired).await;
    let peers = paired.serving.peers().await;
    assert_eq!(peers.len(), 1, "the Serving side keeps the Pairing");
    assert_eq!(peers[0].behind, behind, "{peers:?}");
}

#[tokio::test]
async fn a_spawn_on_a_remote_too_old_to_work_with_names_it_to_update_and_heals_as_it_does() {
    let mut paired = PairedServers::start("remote-delegation-remote-behind", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    paired.serving = paired.serving.restart_speaking(OLDER).await;
    let directory = paired.serving.workspace().to_owned();

    let refused = delegating
        .client
        .refusal("spawn_subagent", remote_researcher(&directory))
        .await;
    assert!(
        refused.contains("too old for this server to work with"),
        "{refused}"
    );
    assert!(
        refused.contains("once Shaman there is updated"),
        "{refused}"
    );
    assert!(plain(&refused), "{refused}");
    assert_never_asked(&refused);
    assert_eq!(probe(&paired).await.status, RemoteStatus::Behind);
    the_pairing_stands(&paired, false).await;
    let parent = read_session(&paired.peer, delegating.caller).await;
    assert!(
        !parent
            .activities
            .iter()
            .any(|activity| matches!(activity, Activity::Subagent { .. })),
        "a refused spawn stands no row"
    );

    // Updated, the Remote is worked with again, with no second pairing.
    paired.serving = paired
        .serving
        .restart_speaking(PairingProtocol::CURRENT)
        .await;
    probed_until(&paired, RemoteStatus::Available).await;
    let (session_id, _provider) = working_remote(&mut paired, &mut delegating).await;
    read_until(
        &paired.peer,
        delegating.caller,
        "the healed spawn stands its row",
        |snapshot| !rows_for(snapshot, session_id).is_empty(),
    )
    .await;
    paired.shutdown().await;
}

#[tokio::test]
async fn a_spawn_from_a_server_too_old_for_its_remote_names_this_side_to_update_and_heals_as_it_does()
 {
    let mut paired = PairedServers::start("remote-delegation-peer-behind", timings()).await;
    paired.peer = paired.peer.restart_speaking(OLDER).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let directory = paired.serving.workspace().to_owned();

    let refused = delegating
        .client
        .refusal("spawn_subagent", remote_researcher(&directory))
        .await;
    assert!(
        refused.contains("no longer works with a Shaman as old as this server's"),
        "{refused}"
    );
    assert!(refused.contains("once Shaman here is updated"), "{refused}");
    assert!(plain(&refused), "{refused}");
    assert_never_asked(&refused);
    assert_eq!(probe(&paired).await.status, RemoteStatus::Ahead);
    the_pairing_stands(&paired, true).await;

    // This side updated, it spawns there again, with no second pairing, and
    // is listed there as behind no longer.
    drop(delegating);
    paired.peer = paired.peer.restart_speaking(PairingProtocol::CURRENT).await;
    probed_until(&paired, RemoteStatus::Available).await;
    let mut delegating = super::delegating(&mut paired.peer).await;
    working_remote(&mut paired, &mut delegating).await;
    the_pairing_stands(&paired, false).await;
    paired.shutdown().await;
}

#[tokio::test]
async fn a_newer_remote_still_speaking_drives_its_subagent_on_every_route_and_passes_over_the_unknown()
 {
    let mut paired = PairedServers::start("remote-delegation-remote-newer", timings()).await;
    paired.serving = paired.serving.restart_speaking(NEWER_SPEAKING).await;
    let health = probed_until(&paired, RemoteStatus::Available).await;
    assert_eq!(health.protocol_version, Some(NEWER_SPEAKING.version));
    let mut delegating = delegating(&mut paired.peer).await;

    // Spawned there, and followed by its stream.
    let (session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;
    tree_until(
        &paired.peer,
        delegating.caller,
        "the parent's tree holds the remote Subagent, answering",
        |tree| {
            tree.subagents
                .iter()
                .any(|entry| entry.session_id == session_id && !entry.unanswered)
        },
    )
    .await;

    // Its stream tells an event, and a change to its tree, of kinds this
    // build was built without.
    let told = paired.serving.server().session_event_sink();
    told.tell_owning_peer(session_id, BrokeredSubagentEvent::Unknown)
        .expect("tell an event of a kind no build knows");
    told.tell_owning_peer(
        session_id,
        BrokeredSubagentEvent::TreeChanged {
            update: SubagentTreeUpdate {
                revision: SubagentTreeRevision(u64::MAX),
                change: SubagentTreeChange::Unknown,
            },
        },
    )
    .expect("tell a tree change of a kind no build knows");

    // Read there.
    let reading = delegating.client.read_subagent(session_id).await;
    assert_eq!(reading["origin"], json!(REMOTE), "{reading}");
    assert_eq!(reading["status"], json!("working"), "{reading}");

    // Its inherited posture told it there.
    let bypass = claude_posture(ClaudePermissionMode::BypassPermissions);
    pin(&paired.peer, delegating.caller, bypass.clone()).await;
    remote_posture_becomes(
        &paired,
        session_id,
        &bypass,
        "the newer Remote's Subagent inherits the posture pinned on its parent",
    )
    .await;

    // Its stretch settled, the Report lands past what was passed over.
    write_agent_message(&provider, "Mapped.").await;
    complete(&provider).await;
    let report = the_subagent_report(&steered_reports(&mut delegating.caller_provider).await);
    assert!(report.contains("Mapped."), "{report}");
    read_until(
        &paired.peer,
        delegating.caller,
        "the settled stretch's row settles completed",
        |snapshot| {
            latest_row_status(snapshot, session_id).map(|(status, _)| status)
                == Some(ActivityStatus::Completed)
        },
    )
    .await;
    let tree = tree_until(
        &paired.peer,
        delegating.caller,
        "the parent's tree still holds the remote Subagent, answering",
        |tree| {
            tree.subagents
                .iter()
                .any(|entry| entry.session_id == session_id && !entry.unanswered)
        },
    )
    .await;
    assert_eq!(tree.subagents.len(), 1, "{tree:?}");

    // Sent more work there.
    let sent = delegating
        .client
        .send_to_subagent(session_id, "Map the seams of the cache too.")
        .await;
    assert_eq!(sent["delivered"], json!("resumed"), "{sent}");
    let turn = timeout(PROGRESS_DEADLINE, provider.next_turn())
        .await
        .expect("the Delegation resumes the Subagent on the newer Remote");
    assert!(
        turn.prompt().contains("Map the seams of the cache too."),
        "{}",
        turn.prompt()
    );
    turn.succeed();
    paired.shutdown().await;
}

#[tokio::test]
async fn a_newer_remotes_unknown_change_and_activity_reach_a_client_here_through_its_proxy_and_its_following_carries_on()
 {
    use eventsource_stream::Eventsource;
    use futures_util::StreamExt;
    use shaman::protocol::{
        ActivityId, SESSION_SNAPSHOT_EVENT, SESSION_UPDATED_EVENT, SessionChange, SessionUpdate,
    };

    let mut paired =
        PairedServers::start("remote-delegation-remote-newer-reading", timings()).await;
    paired.serving = paired.serving.restart_speaking(NEWER_SPEAKING).await;
    probed_until(&paired, RemoteStatus::Available).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, provider) = working_remote(&mut paired, &mut delegating).await;

    // A Client here follows the Subagent's Session through this Server's
    // proxy to the remote, as it follows any Session there.
    let opened = paired
        .peer
        .ask_remote(
            REMOTE,
            Method::GET,
            &format!("/v1/sessions/{session_id}/events"),
            None,
        )
        .await;
    assert_eq!(opened.status(), StatusCode::OK);
    let mut events = opened.bytes_stream().eventsource();
    let mut next_event = async || {
        timeout(PROGRESS_DEADLINE, events.next())
            .await
            .expect("the stream says something")
            .expect("the stream stays open")
            .expect("the event reads")
    };
    assert_eq!(next_event().await.event, SESSION_SNAPSHOT_EVENT);

    // The remote, newer than this Server, tells a change of a kind this
    // build was built without, and an Activity of one.
    let turn_id = read_session(&paired.serving, session_id)
        .await
        .turns
        .last()
        .expect("the Subagent's Turn")
        .id;
    let placeholder = ActivityId::new();
    paired
        .serving
        .server()
        .session_event_sink()
        .publish(
            session_id,
            vec![
                SessionChange::Unknown,
                SessionChange::ActivityAdded {
                    activity: Activity::Unknown {
                        id: placeholder,
                        turn_id: Some(turn_id),
                        kind: "deploy_preview".to_owned(),
                    },
                },
            ],
        )
        .await
        .expect("tell a change and an Activity of kinds no build knows");

    // Both reach the Client through this Server, read as what this build
    // does not know.
    let update: SessionUpdate = loop {
        let event = next_event().await;
        if event.event != SESSION_UPDATED_EVENT {
            continue;
        }
        let update: SessionUpdate =
            serde_json::from_str(&event.data).expect("a newer remote's update reads");
        if update.changes.contains(&SessionChange::Unknown) {
            break update;
        }
    };
    assert_eq!(
        update.changes[..2],
        [
            SessionChange::Unknown,
            SessionChange::ActivityAdded {
                activity: Activity::Unknown {
                    id: placeholder,
                    turn_id: Some(turn_id),
                    kind: "deploy_preview".to_owned(),
                },
            },
        ]
    );
    // A stream still open through the proxy would hold this Server's stop.
    drop(events);
    let read = paired
        .peer
        .ask_remote(
            REMOTE,
            Method::GET,
            &format!("/v1/sessions/{session_id}"),
            None,
        )
        .await;
    assert_eq!(read.status(), StatusCode::OK);
    let read: SessionSnapshot = read.json().await.expect("a newer remote's Session reads");
    assert!(
        read.activities.iter().any(|activity| matches!(
            activity,
            Activity::Unknown { id, kind, .. } if *id == placeholder && kind == "deploy_preview"
        )),
        "the Activity holds its place, of the kind it was sent as"
    );

    // Following the Subagent there carries on: its stretch settled, the
    // parent here is told, and its row settles.
    write_agent_message(&provider, "Mapped.").await;
    complete(&provider).await;
    let report = the_subagent_report(&steered_reports(&mut delegating.caller_provider).await);
    assert!(report.contains("Mapped."), "{report}");
    read_until(
        &paired.peer,
        delegating.caller,
        "the settled stretch's row settles completed",
        |snapshot| {
            latest_row_status(snapshot, session_id).map(|(status, _)| status)
                == Some(ActivityStatus::Completed)
        },
    )
    .await;

    // The remote standing in for a newer one is this build, which holds the
    // placeholder it was handed but never stores it, and says so as it
    // stops; a newer remote stores the kind it knows.
    paired.peer.shutdown().await;
    let stopped = paired.serving.stopped().await;
    let refused = format!(
        "{:#}",
        stopped.expect_err("the placeholder is never stored")
    );
    assert!(
        refused.contains(&format!(
            "Activity {placeholder} is of a kind this build does not know, and is never stored"
        )),
        "{refused}"
    );
}
