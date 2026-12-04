//! A remote brokered Subagent across a restart of the Serving Server: its
//! owning Peer reads it, sends it work and sets its posture as before, though
//! its tree is read back from storage only as the Peer asks; and one whose
//! Peer is no longer served once the Server starts is deleted then.

use shaman::protocol::{
    ActId, BrokeredDelegationOutcome, BrokeredSubagentReading, BrokeredSubagentStatus,
    SendBrokeredDelegationResponse,
};

use super::*;

#[tokio::test]
async fn the_owning_peer_reads_delegates_to_and_sets_the_posture_of_its_subagent_after_a_restart() {
    let mut paired = PairedServers::start("remote-restarted", timings()).await;
    let (session_id, provider) = working_subagent(&mut paired).await;
    write_agent_message(&provider, "Done before the restart.").await;
    complete(&provider).await;
    read_until(
        &paired.serving,
        session_id,
        "its stretch settles",
        |snapshot| snapshot.session.working_since.is_none(),
    )
    .await;
    drop(provider);
    paired.serving = paired.serving.restart().await;

    let reading = brokered_reading(&paired.peer, session_id).await;
    assert_eq!(
        reading.status(),
        StatusCode::OK,
        "{:?}",
        reading.text().await
    );
    let reading: BrokeredSubagentReading = brokered_reading(&paired.peer, session_id)
        .await
        .json()
        .await
        .expect("decode the reading");
    assert_eq!(reading.status, BrokeredSubagentStatus::Completed);
    assert_eq!(reading.message.as_deref(), Some("Done before the restart."));

    let posture = paired
        .peer
        .ask_remote(
            REMOTE,
            Method::PUT,
            &format!("/v1/sessions/{session_id}/remote-parent-posture"),
            Some(&json!({})),
        )
        .await;
    assert_eq!(posture.status(), StatusCode::NO_CONTENT);

    let request = delegation(ActId::new(), "Now the tests.", "steer");
    let (answer, (_, prompt)) = tokio::join!(
        delegate(&paired.peer, session_id, &request),
        run_spawned(&mut paired.serving.provider),
    );
    assert_eq!(answer.status(), StatusCode::OK);
    let answer: SendBrokeredDelegationResponse = answer.json().await.expect("decode the answer");
    assert_eq!(answer.delivered, BrokeredDelegationOutcome::Resumed);
    assert!(prompt.ends_with("Now the tests."), "{prompt}");

    paired.shutdown().await;
}

#[tokio::test]
async fn a_subagent_whose_peer_is_no_longer_served_is_deleted_as_the_server_starts() {
    let mut paired = PairedServers::start("remote-unserved", timings()).await;
    let (session_id, provider) = working_subagent(&mut paired).await;
    complete(&provider).await;
    drop(provider);
    // The Pairing ends while the Server is stopped, with nothing running to
    // let go of what it held for the Peer.
    paired.serving = paired
        .serving
        .restart_with(|data_dir| {
            std::fs::remove_file(data_dir.join("peers.json")).expect("forget every Peer");
        })
        .await;
    until_gone(
        &paired.serving,
        session_id,
        "a Peer's Subagent outliving its Pairing is deleted as the Server starts",
    )
    .await;

    paired.shutdown().await;
}
