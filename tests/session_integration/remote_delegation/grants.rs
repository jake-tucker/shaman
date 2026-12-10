//! What a Remote lets a Server's Agents do there (ADR-0106): a Remote that
//! stops letting them act stops and deletes, at once and with everything
//! beneath it, each Subagent they own there, and the Agent that spawned it is
//! told so; and nothing more of theirs is taken up there until it lets them
//! again. Everything else of the Pairing goes on.

use shaman::protocol::{Peer, PeerCapability, UpdatePeerRequest};

use super::failures::until_gone;
use super::*;

/// Has the Peer of `paired` hold `capabilities` on the Serving Server.
async fn hold(paired: &PairedServers, capabilities: &[PeerCapability]) {
    let edited = paired
        .serving
        .ask(
            Method::PATCH,
            &format!("/v1/pairing/peers/{}", paired.peer_fingerprint),
            Some(
                &serde_json::to_value(UpdatePeerRequest {
                    capabilities: Some(capabilities.to_vec()),
                    posture_ceiling: None,
                })
                .unwrap(),
            ),
        )
        .await;
    assert_eq!(edited.status(), StatusCode::OK);
    let edited: Peer = edited.json().await.expect("decode the Peer");
    assert_eq!(edited.capabilities.as_deref(), Some(capabilities));
}

/// All a Peer may hold but having its Agents act.
fn all_but_agents() -> Vec<PeerCapability> {
    PeerCapability::ALL
        .into_iter()
        .filter(|capability| *capability != PeerCapability::AgentsRemote)
        .collect()
}

#[tokio::test]
async fn a_remote_that_stops_letting_agents_act_deletes_what_they_own_there_and_tells_the_parent() {
    let mut paired = PairedServers::start("remote-delegation-disallowed", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let directory = paired.serving.workspace().to_owned();
    let spawned = spawn_remote(&mut delegating, &directory).await;
    let session_id: SessionId = serde_json::from_value(spawned["session_id"].clone()).unwrap();
    let (_provider, mut remote_client) = run_spawned_on_broker(&mut paired.serving.provider).await;
    // The Subagent delegates in turn, on its own Server, and that Server's own
    // user has work there too.
    let beneath = remote_client
        .call_tool(
            "spawn_subagent",
            json!({
                "provider": "claude",
                "model": "haiku",
                "name": "Reader",
                "description": "Read the tests",
                "prompt": "Read the tests.",
            }),
        )
        .await;
    assert_ne!(beneath["isError"], json!(true), "{beneath}");
    let beneath: SessionId =
        serde_json::from_value(beneath["structuredContent"]["session_id"].clone()).unwrap();
    let (_beneath_provider, _) = run_spawned(&mut paired.serving.provider).await;
    let users = super::delegating(&mut paired.serving).await;

    hold(&paired, &all_but_agents()).await;

    for (gone, what) in [
        (session_id, "what the Peer's Agent spawned is deleted"),
        (beneath, "and what that one spawned in turn"),
    ] {
        until_gone(&paired.serving, gone, what).await;
    }
    assert_eq!(
        read_session(&paired.serving, users.caller).await.session.id,
        users.caller,
        "the Server's own work is left as it was"
    );
    let report = the_subagent_report(&steered_reports(&mut delegating.caller_provider).await);
    assert!(report.contains("failed"), "{report}");
    read_until(
        &paired.peer,
        delegating.caller,
        "its row here settles failed",
        |snapshot| {
            latest_row_status(snapshot, session_id).map(|(status, _)| status)
                == Some(ActivityStatus::Failed)
        },
    )
    .await;

    // Nothing more is begun there, and what its user may do still is.
    let refused = delegating
        .client
        .refusal("spawn_subagent", remote_researcher(&directory))
        .await;
    assert!(
        refused.contains(PeerCapability::AgentsRemote.refusal()),
        "{refused}"
    );
    assert!(paired.serving.provider.try_next_start().is_none());
    let listed = paired
        .peer
        .ask_remote(REMOTE, Method::GET, "/v1/sessions", None)
        .await;
    assert_eq!(listed.status(), StatusCode::OK);

    // Let act again, they do, and nothing of before comes back.
    hold(&paired, &PeerCapability::ALL).await;
    let (again, _provider) = working_remote(&mut paired, &mut delegating).await;
    assert_ne!(again, session_id);
    paired.shutdown().await;
}

/// A deletion owed a Remote that has since let go of what its Agents owned
/// there is owed no longer: refused it, this Server asks no more.
#[tokio::test]
async fn a_deletion_owed_a_remote_that_paused_this_server_is_asked_no_more() {
    let mut paired = PairedServers::start("remote-delegation-owed-paused", timings()).await;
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
    hold(&paired, &[]).await;
    let deleted = paired
        .peer
        .ask(
            Method::DELETE,
            &format!("/v1/sessions/{}", delegating.caller),
            None,
        )
        .await;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    paired.serving.route_mut().set_online(true).await;

    until_gone(&paired.serving, session_id, "it is gone there").await;
    // It is asked again many times as often while it is owed.
    until_unfollowed(&paired).await;
    paired.shutdown().await;
}

/// An edit that leaves a Peer's Agents acting leaves what they own be.
#[tokio::test]
async fn an_edit_that_still_lets_agents_act_leaves_their_subagents_working() {
    let mut paired = PairedServers::start("remote-delegation-still-allowed", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, provider) = working_remote(&mut paired, &mut delegating).await;

    hold(
        &paired,
        &[PeerCapability::SessionsRead, PeerCapability::AgentsRemote],
    )
    .await;
    complete(&provider).await;

    let report = the_subagent_report(&steered_reports(&mut delegating.caller_provider).await);
    assert!(report.contains("completed"), "{report}");
    assert_eq!(
        read_session(&paired.serving, session_id).await.session.id,
        session_id
    );
    paired.shutdown().await;
}

/// A Subagent whose Peer stopped being let act while its Server was stopped
/// is deleted as that Server starts, as one whose Pairing ended is.
#[tokio::test]
async fn a_server_starting_deletes_what_a_peer_no_longer_let_act_owns_there() {
    let mut paired = PairedServers::start("remote-delegation-disallowed-apart", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, _provider) = working_remote(&mut paired, &mut delegating).await;

    paired.serving = paired
        .serving
        .restart_with(|data| {
            let records = data.join("peers.json");
            let mut peers: Value =
                serde_json::from_slice(&std::fs::read(&records).expect("read the Peers")).unwrap();
            peers[0]["capabilities"] = json!(["sessions:read"]);
            std::fs::write(records, peers.to_string()).expect("write the Peers");
        })
        .await;

    until_gone(
        &paired.serving,
        session_id,
        "nothing is left there that no one may reach",
    )
    .await;
    paired.shutdown().await;
}
