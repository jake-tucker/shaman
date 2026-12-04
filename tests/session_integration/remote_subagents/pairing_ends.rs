//! A Pairing ending on the Serving Server — its user revoking the Peer, or
//! the Peer withdrawing — stops and deletes every remote brokered Subagent
//! that Peer owns there, and everything beneath each, so nothing of them is
//! left working or on disk unseen.

use super::*;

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
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

#[tokio::test]
async fn revoking_a_peer_stops_and_deletes_every_subagent_it_owns() {
    let mut paired = PairedServers::start("remote-revoked", timings()).await;
    let (owned, _provider) = working_subagent(&mut paired).await;
    let (other, _) = paired.another_peer("remote-revoked", timings()).await;
    let kept = SessionId::new();
    spawned(
        &other,
        &spawn_request(
            kept,
            SessionId::new(),
            SessionId::new(),
            paired.serving.workspace(),
        ),
    )
    .await;

    let peer_id = paired
        .serving
        .peers()
        .await
        .into_iter()
        .find(|peer| peer.fingerprint == paired.peer_fingerprint)
        .expect("the Serving Server lists its Peer")
        .id;
    let revoked = paired
        .serving
        .ask(
            Method::DELETE,
            &format!("/v1/pairing/peers/{peer_id}"),
            None,
        )
        .await;
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    until_gone(
        &paired.serving,
        owned,
        "the revoked Peer's Subagent is deleted",
    )
    .await;
    assert_eq!(
        read_session(&paired.serving, kept).await.session.id,
        kept,
        "another Peer's Subagent is left as it was"
    );

    other.shutdown().await;
    paired.shutdown().await;
}

#[tokio::test]
async fn a_peer_withdrawing_stops_and_deletes_every_subagent_it_owns() {
    let mut paired = PairedServers::start("remote-withdrawn", timings()).await;
    let (owned, _provider) = working_subagent(&mut paired).await;

    let withdrawn = paired
        .peer
        .ask(
            Method::DELETE,
            &format!("/v1/pairing/remotes/{REMOTE}"),
            None,
        )
        .await;
    assert!(withdrawn.status().is_success(), "{:?}", withdrawn.status());
    until_gone(
        &paired.serving,
        owned,
        "the withdrawn Peer's Subagent is deleted",
    )
    .await;

    paired.shutdown().await;
}
