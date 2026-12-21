//! A Pairing ending on the Serving Server — its user revoking the Peer, or
//! the Peer withdrawing — stops and deletes every remote brokered Subagent
//! that Peer owns there, and everything beneath each, so nothing of them is
//! left working or on disk unseen.

use super::*;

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
async fn removing_every_peer_at_once_stops_and_deletes_every_subagent_each_owns() {
    let mut paired = PairedServers::start("remote-all-removed", timings()).await;
    let (owned, _provider) = working_subagent(&mut paired).await;
    let (other, _) = paired.another_peer("remote-all-removed", timings()).await;
    let others = SessionId::new();
    spawned(
        &other,
        &spawn_request(
            others,
            SessionId::new(),
            SessionId::new(),
            paired.serving.workspace(),
        ),
    )
    .await;

    let peers = paired
        .serving
        .ask(Method::GET, "/v1/pairing/peers", None)
        .await
        .json::<Vec<shaman::protocol::Peer>>()
        .await
        .unwrap();
    let offers = paired
        .serving
        .ask(Method::GET, "/v1/pairing/offers", None)
        .await
        .json::<shaman::protocol::PairBackOffers>()
        .await
        .unwrap();
    let review = shaman::protocol::InboundReview::capture(&peers, &offers, &Default::default());
    assert_eq!(review.offers.work.len(), 2);
    let mut stale = review.clone();
    stale.offers.work[0].session = SessionId::new();
    let rejected = paired
        .serving
        .ask(Method::DELETE, "/v1/pairing/peers", Some(&json!(stale)))
        .await;
    assert!(!rejected.status().is_success());
    let removed = paired
        .serving
        .ask(Method::DELETE, "/v1/pairing/peers", Some(&json!(review)))
        .await;
    assert_eq!(removed.status(), StatusCode::OK);
    assert_eq!(
        removed.json::<Value>().await.unwrap(),
        json!({ "removed": 2, "invite_discarded": false })
    );
    for session_id in [owned, others] {
        until_gone(
            &paired.serving,
            session_id,
            "each removed Peer's Subagent is deleted",
        )
        .await;
    }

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

#[tokio::test]
async fn a_pairing_ending_deletes_the_whole_tree_a_peers_subagent_heads_and_reclaims_its_worktree()
{
    use crate::session_integration::repositories::git;

    // No scheduled pass reclaims anything here: the deletion's own does.
    let mut paired = PairedServers::start(
        "remote-revoked-tree",
        timings().without_scheduled_worktree_reclaim(),
    )
    .await;
    let repository = paired.serving.workspace().join("atlas");
    std::fs::create_dir_all(&repository).expect("create a Repository");
    git(&repository, &["init", "-b", "main"]);
    git(
        &repository,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ],
    );
    let owned = SessionId::new();
    let mut request = spawn_request(owned, SessionId::new(), SessionId::new(), &repository);
    request["worktree"] = json!("map-seams");
    let answer = spawned(&paired.peer, &request).await;
    let worktree = answer
        .worktree
        .expect("the spawn names the Worktree it made")
        .directory;
    let (provider, mut client) = started_on_broker(&mut paired.serving.provider).await;
    let child = client.spawn_subagent(local_spawn("reader")).await;
    let (child_provider, _child_client) = started_on_broker(&mut paired.serving.provider).await;
    complete(&provider).await;
    complete(&child_provider).await;
    assert!(worktree.is_dir(), "the tree works in its Managed Worktree");

    let withdrawn = paired
        .peer
        .ask(
            Method::DELETE,
            &format!("/v1/pairing/remotes/{REMOTE}"),
            None,
        )
        .await;
    assert!(withdrawn.status().is_success(), "{:?}", withdrawn.status());
    for gone in [owned, child] {
        until_gone(
            &paired.serving,
            gone,
            "the withdrawn Peer's whole tree is deleted",
        )
        .await;
    }
    timeout(PROGRESS_DEADLINE, async {
        while worktree.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the Managed Worktree the tree worked in is reclaimed");

    paired.shutdown().await;
}

#[tokio::test]
async fn either_removal_leaves_the_independent_reverse_pairing_working() {
    for withdraw in [false, true] {
        let mut paired = PairedServers::start("one-direction", timings()).await;
        paired.peer.serve().await;
        paired.serving.pair_with(&paired.peer, "reverse").await;
        let [peer] = &paired.serving.peers().await[..] else {
            panic!("one peer")
        };
        assert_eq!(
            paired
                .peer
                .ask_remote(REMOTE, Method::GET, "/v1/sessions", None)
                .await
                .status(),
            StatusCode::OK
        );
        if withdraw {
            let answer = paired
                .peer
                .client()
                .await
                .remove_remote(REMOTE)
                .await
                .unwrap();
            assert!(answer.acknowledged);
        } else {
            paired
                .serving
                .client()
                .await
                .administration()
                .remove_reviewed_peer(&peer.id, peer.paired_at)
                .await
                .unwrap();
        }
        assert!(paired.serving.peers().await.is_empty());
        assert_eq!(paired.peer.peers().await.len(), 1);
        assert_eq!(
            paired
                .serving
                .ask_remote("reverse", Method::GET, "/v1/sessions", None)
                .await
                .status(),
            StatusCode::OK
        );
        paired.shutdown().await;
    }
}
