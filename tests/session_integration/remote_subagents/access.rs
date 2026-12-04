//! Who may ask what of a remote brokered Subagent (ADR-0095): any Client of
//! the Serving Server, and any Peer, may see it, follow its Session and stop
//! it; only the Peer that spawned it may read its brokered reading, send it
//! work, set its inherited posture, follow its brokered events or delete it;
//! and it Moves for that Peer and for the Serving Server's own user alone.

use shaman::protocol::SubagentTreeSnapshot;

use super::*;

#[tokio::test]
async fn another_peer_sees_and_stops_a_subagent_it_does_not_own_but_asks_nothing_owned() {
    let mut paired = PairedServers::start("remote-access", timings()).await;
    let (session_id, mut provider) = working_subagent(&mut paired).await;
    let (other, _) = paired.another_peer("remote-access", timings()).await;

    let seen = other
        .ask_remote(
            REMOTE,
            Method::GET,
            &format!("/v1/sessions/{session_id}"),
            None,
        )
        .await;
    assert_eq!(seen.status(), StatusCode::OK, "another Peer sees it");
    let tree = other
        .ask_remote(
            REMOTE,
            Method::GET,
            &format!("/v1/sessions/{session_id}/subagent-tree"),
            None,
        )
        .await;
    assert_eq!(tree.status(), StatusCode::OK);
    let snapshot = first_tree_snapshot(tree).await;
    assert_eq!(snapshot.top_level.session_id, session_id);
    assert_eq!(
        snapshot
            .top_level
            .remote_parent
            .as_ref()
            .map(|parent| parent.peer_fingerprint.as_str()),
        Some(paired.peer_fingerprint.as_str()),
        "its tree here is headed by it, naming the Peer that spawned it"
    );

    assert_eq!(
        refused_with(brokered_reading(&other, session_id).await).await,
        (StatusCode::FORBIDDEN, SessionErrorCode::NotOwningPeer),
        "another Peer reads no brokered reading of it"
    );
    assert_eq!(
        refused_with(brokered_reading_locally(&paired.serving, session_id).await).await,
        (StatusCode::FORBIDDEN, SessionErrorCode::NotOwningPeer),
        "nor does a Client of the Serving Server"
    );
    let deleted = other
        .ask_remote(
            REMOTE,
            Method::DELETE,
            &format!("/v1/sessions/{session_id}"),
            None,
        )
        .await;
    assert_eq!(
        refused_with(deleted).await,
        (StatusCode::FORBIDDEN, SessionErrorCode::NotOwningPeer),
        "another Peer deletes none of it"
    );
    let moved = other
        .ask_remote(
            REMOTE,
            Method::POST,
            &format!("/v1/sessions/{session_id}/move"),
            Some(&json!({ "destination": { "path": paired.serving.workspace() } })),
        )
        .await;
    assert_eq!(
        refused_with(moved).await,
        (StatusCode::FORBIDDEN, SessionErrorCode::NotOwningPeer),
        "nor Moves it"
    );
    let deleted_locally = paired
        .serving
        .ask(Method::DELETE, &format!("/v1/sessions/{session_id}"), None)
        .await;
    assert_eq!(
        refused_with(deleted_locally).await,
        (StatusCode::CONFLICT, SessionErrorCode::SubagentSession),
        "and a Client of the Serving Server deletes it only with its parent"
    );

    let interrupt = format!("/v1/sessions/{session_id}/interrupt");
    let (stopped, ()) = tokio::join!(
        other.ask_remote(REMOTE, Method::POST, &interrupt, None),
        async {
            timeout(PROGRESS_DEADLINE, provider.next_interrupt())
                .await
                .expect("another Peer's stop reaches the Subagent's Provider")
                .succeed();
        }
    );
    assert!(stopped.status().is_success(), "{:?}", stopped.status());

    other.shutdown().await;
    paired.shutdown().await;
}

#[tokio::test]
async fn the_owning_peer_deletes_its_subagent_whatever_still_works_in_it() {
    let mut paired = PairedServers::start("remote-delete", timings()).await;
    let (session_id, _provider) = working_subagent(&mut paired).await;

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
    let gone = paired
        .serving
        .ask(Method::GET, &format!("/v1/sessions/{session_id}"), None)
        .await;
    assert_eq!(
        gone.status(),
        StatusCode::NOT_FOUND,
        "nothing of it is left"
    );

    paired.shutdown().await;
}

/// How a Client of `server` asks the brokered reading of `session_id`.
async fn brokered_reading_locally(
    server: &HostedServer,
    session_id: SessionId,
) -> reqwest::Response {
    server
        .ask(
            Method::GET,
            &format!("/v1/sessions/{session_id}/brokered-reading"),
            None,
        )
        .await
}

/// The snapshot a Subagent tree stream opens with.
async fn first_tree_snapshot(response: reqwest::Response) -> SubagentTreeSnapshot {
    use eventsource_stream::Eventsource;
    use futures_util::StreamExt;
    let mut events = response.bytes_stream().eventsource();
    let event = timeout(PROGRESS_DEADLINE, events.next())
        .await
        .expect("the tree stream opens")
        .expect("the tree stream holds an event")
        .expect("the event reads");
    serde_json::from_str(&event.data).expect("the stream opens with the tree")
}
