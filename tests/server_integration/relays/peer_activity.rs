//! What a Serving Server's own Clients are told of its Peers' comings and
//! goings, and every Pairing ended at once: when each Peer paired and was last
//! seen, which are connected, and that one merely heard from again is no news.

use http_body_util::Full;
use hyper::{Request, StatusCode};
use shaman::protocol::{
    InviteState, PROTOCOL_FLOOR, Peer, PeerCapability, PeersRemoved, SessionTimestamp,
    UpdatePeerRequest,
};

use super::{pair_back::hostile, pairing::REMOTE, *};

impl TestServer {
    /// The one Peer it lists.
    async fn its_peer(&self) -> Peer {
        let mut peers = self.client.list_peers().await.expect("list the Peers");
        assert_eq!(peers.len(), 1, "{peers:?}");
        peers.remove(0)
    }

    /// The Peers its Client is next told of, unasked.
    async fn next_told_peers(&mut self) -> Vec<Peer> {
        timeout(PROGRESS_DEADLINE, async {
            loop {
                match self.client.next().await {
                    Some(ManagedEvent::Peers(peers)) => return peers,
                    Some(_) => {}
                    None => panic!("the Client stopped hearing from its Server"),
                }
            }
        })
        .await
        .expect("the Client is told of the Peers")
    }

    /// Has its one Peer hold `capability` alone, and answers the Peer as the
    /// Client was next told of it: the edit, unless anything was told before.
    async fn told_next_of_an_edit(&mut self, capability: PeerCapability) -> Peer {
        self.allow_its_peer(capability).await;
        let mut told = self.next_told_peers().await;
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(
            told[0].grant.capabilities.as_deref(),
            Some(&[capability][..]),
            "nothing was told before the edit: {told:?}"
        );
        told.remove(0)
    }

    async fn allow_its_peer(&self, capability: PeerCapability) {
        let peer = self.its_peer().await;
        self.client
            .update_peer(&peer.id, &UpdatePeerRequest::holding([capability]))
            .await
            .expect("edit the Peer's Grant");
    }

    /// When its one Peer was last seen, as `peers.json` holds it, where that
    /// is written whole.
    fn stored_last_seen(&self) -> Option<SessionTimestamp> {
        let stored = std::fs::read(self.config.data_dir().join("peers.json")).ok()?;
        let stored: serde_json::Value = serde_json::from_slice(&stored).ok()?;
        serde_json::from_value(stored[0]["last_seen_at"].clone()).ok()
    }

    async fn stop(&mut self) {
        self.server
            .take()
            .expect("the Server is running")
            .shutdown()
            .await
            .expect("stop the Server");
    }
}

/// A Server paired with `workstation` and stopped since: it is heard from only
/// as a test speaks with its key, which holds no connection yet.
async fn peer_at_rest(workstation: &TestServer, channel: &str) -> TestServer {
    let mut peer = TestServer::start(channel).await;
    let invite = workstation.invite(vec![workstation.way()]).await;
    peer.redeem_as(invite, REMOTE).await.expect("pair");
    peer.stop().await;
    let fingerprint = peer.fingerprint();
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let peers = workstation.client.list_peers().await.unwrap();
            if peers
                .iter()
                .any(|peer| peer.fingerprint == fingerprint && !peer.connected)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("a Server that stopped is connected no longer");
    peer
}

/// A workstation and its one Peer at rest, everything the workstation's Client
/// was told while they paired already heard.
async fn paired_at_rest(channel: &str, timings: ServerTimings) -> (TestServer, TestServer) {
    let mut workstation =
        TestServer::with_timings(&format!("{channel}-workstation"), timings).await;
    workstation.serve().await;
    let laptop = peer_at_rest(&workstation, &format!("{channel}-laptop")).await;
    // The first authenticated request can persist newly learned sharing
    // support. Establish it before measuring ordinary last-seen updates.
    let mut initial = hostile(&laptop, &workstation).await;
    assert_eq!(initial.health().await.unwrap(), StatusCode::OK);
    drop(initial);
    timeout(PROGRESS_DEADLINE, async {
        while workstation.its_peer().await.connected {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("initial health connection closed");
    let last = PeerCapability::UsageRead;
    workstation.allow_its_peer(last).await;
    loop {
        let told = workstation.next_told_peers().await;
        if told
            .iter()
            .any(|peer| peer.grant.capabilities.as_deref() == Some(&[last][..]))
        {
            return (workstation, laptop);
        }
    }
}

/// Asks `workstation` for its health over `connection` until it lists its one
/// Peer as seen later than `before`, answering when.
async fn seen_after(
    workstation: &TestServer,
    connection: &mut serving::Multiplexed,
    before: Option<SessionTimestamp>,
) -> SessionTimestamp {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            assert_eq!(connection.health().await.unwrap(), StatusCode::OK);
            let seen = workstation.its_peer().await.last_seen_at;
            if seen > before {
                return seen.expect("later than something is some time");
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("asking has the Peer seen later")
}

/// A Peer's request for the Server's health, stating `version` as the one it
/// speaks.
fn health_speaking(version: u32) -> Request<Full<axum::body::Bytes>> {
    Request::get("https://localhost/health")
        .header("x-shaman-protocol-version", version)
        .body(Full::default())
        .unwrap()
}

#[tokio::test]
async fn a_peer_is_listed_by_when_it_last_paired_and_one_paired_before_that_was_kept_by_none() {
    let mut workstation = TestServer::start("peer-paired-at-workstation").await;
    workstation.serve().await;
    let mut laptop = TestServer::start("peer-paired-at-laptop").await;

    let mut paired_before = SessionTimestamp(0);
    for name in [REMOTE, "again"] {
        tokio::time::sleep(Duration::from_millis(2)).await;
        let before = SessionTimestamp::now();
        let invite = workstation.invite(vec![workstation.way()]).await;
        laptop.redeem_as(invite, name).await.expect("pair");
        let peer = workstation.its_peer().await;
        let paired_at = peer.paired_at.expect("it says when it paired");
        assert!(before <= paired_at && paired_at <= SessionTimestamp::now());
        assert!(paired_before < paired_at, "enrolling again pairs it anew");
        assert!(peer.last_seen_at >= Some(paired_at), "{peer:?}");
        paired_before = paired_at;
    }

    laptop.stop().await;
    workstation.restart().await;
    assert_eq!(
        workstation.its_peer().await.paired_at,
        Some(paired_before),
        "it is kept"
    );
    workstation
        .restart_having_stored("peers.json", |stored| {
            let peer = stored[0].as_object_mut().unwrap();
            peer.remove("paired_at").expect("it was stored");
            peer.remove("last_seen_at").expect("it was stored");
        })
        .await;
    let before = workstation.its_peer().await;
    assert_eq!((before.paired_at, before.last_seen_at), (None, None));
    let mut connection = hostile(&laptop, &workstation).await;
    seen_after(&workstation, &mut connection, None).await;
    assert_eq!(workstation.its_peer().await.paired_at, None);

    workstation.shutdown().await;
}

#[tokio::test]
async fn a_peer_coming_going_or_found_behind_is_told_and_one_heard_from_again_is_not() {
    let (mut workstation, laptop) = paired_at_rest("peer-connected", relay_timings()).await;
    let at_rest = workstation.its_peer().await;
    assert!(!at_rest.connected);

    let mut first = hostile(&laptop, &workstation).await;
    let told = workstation.next_told_peers().await.remove(0);
    assert!(told.connected && told.last_seen_at >= at_rest.last_seen_at);

    // New requests alone publish nothing. A change in the number of
    // active paths does publish an updated connection count.
    let mut seen = told.last_seen_at;
    for _ in 0..3 {
        seen = Some(seen_after(&workstation, &mut first, seen).await);
    }
    let mut second = hostile(&laptop, &workstation).await;
    assert_eq!(second.health().await.unwrap(), StatusCode::OK);
    let opened = workstation.next_told_peers().await.remove(0);
    assert_eq!(opened.active_paths[0].connections, 2);
    let told = workstation
        .told_next_of_an_edit(PeerCapability::SessionsRead)
        .await;
    assert!(told.connected && told.last_seen_at >= seen, "{told:?}");

    drop(first);
    assert_eq!(second.health().await.unwrap(), StatusCode::OK);
    let remaining = workstation.next_told_peers().await.remove(0);
    assert_eq!(remaining.active_paths[0].connections, 1);
    let told = workstation
        .told_next_of_an_edit(PeerCapability::UsageRead)
        .await;
    assert!(told.connected, "it holds another connection: {told:?}");

    for (version, status, behind) in [
        (PROTOCOL_FLOOR - 1, StatusCode::CONFLICT, true),
        (PROTOCOL_VERSION, StatusCode::OK, false),
    ] {
        let (answered, _) = second.ask(health_speaking(version)).await.unwrap();
        assert_eq!(answered, status);
        let told = workstation.next_told_peers().await.remove(0);
        assert_eq!((told.behind, told.connected), (behind, true));
    }

    let seen = workstation.its_peer().await.last_seen_at;
    drop(second);
    let told = workstation.next_told_peers().await.remove(0);
    assert!(!told.connected, "{told:?}");
    assert!(told.last_seen_at >= seen, "it was seen until it went");
    assert_eq!(told.paired_at, at_rest.paired_at);
    workstation.shutdown().await;
}

#[tokio::test]
async fn when_a_peer_was_last_seen_is_kept_in_memory_and_stored_as_the_server_stops() {
    // As often as a Server stores it in earnest, so nothing here waits it out.
    let (mut workstation, laptop) = paired_at_rest("peer-seen-stop", relay_timings()).await;
    let stored = workstation.stored_last_seen();
    assert!(stored.is_some(), "it was stored as it was edited");
    let mut connection = hostile(&laptop, &workstation).await;
    let mut seen = stored;
    for _ in 0..3 {
        seen = Some(seen_after(&workstation, &mut connection, seen).await);
    }
    assert_eq!(
        workstation.stored_last_seen(),
        stored,
        "what it asks stores nothing"
    );

    workstation.restart().await;
    assert!(workstation.stored_last_seen() >= seen);
    let peer = workstation.its_peer().await;
    assert!(peer.last_seen_at >= seen && !peer.connected, "{peer:?}");
    workstation.shutdown().await;
}

#[tokio::test]
async fn when_a_peer_was_last_seen_is_stored_every_so_often_though_nothing_else_moves() {
    let (workstation, laptop) = paired_at_rest(
        "peer-seen-interval",
        ServerTimings {
            peer_last_seen_flush_interval: Duration::from_millis(10),
            ..relay_timings()
        },
    )
    .await;
    let mut connection = hostile(&laptop, &workstation).await;
    let mut seen = workstation.its_peer().await.last_seen_at;
    for _ in 0..2 {
        seen = Some(seen_after(&workstation, &mut connection, seen).await);
        timeout(PROGRESS_DEADLINE, async {
            while workstation.stored_last_seen() < seen {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("it is stored a while after it moves, each time");
    }
    workstation.shutdown().await;
}

#[tokio::test]
async fn removing_every_peer_ends_every_pairing_and_the_standing_invite_and_serving_goes_on() {
    let mut workstation = TestServer::start("peers-removed-workstation").await;
    workstation.serve().await;
    let laptop = peer_at_rest(&workstation, "peers-removed-laptop").await;
    let tablet = peer_at_rest(&workstation, "peers-removed-tablet").await;
    let mut connections = [
        hostile(&laptop, &workstation).await,
        hostile(&tablet, &workstation).await,
    ];
    for connection in &mut connections {
        assert_eq!(connection.health().await.unwrap(), StatusCode::OK);
    }
    let standing = workstation.invite(vec![workstation.way()]).await;

    assert_eq!(
        workstation.client.remove_every_peer().await.unwrap(),
        PeersRemoved {
            removed: 2,
            invite_discarded: true
        }
    );
    for connection in &mut connections {
        assert!(connection.ended().await, "what they held open is cut");
    }
    let (mut none_left, mut discarded) = (false, false);
    timeout(PROGRESS_DEADLINE, async {
        while !(none_left && discarded) {
            match workstation.client.next().await.expect("still attached") {
                ManagedEvent::Peers(peers) => none_left = peers.is_empty(),
                ManagedEvent::InviteStanding(invite) => {
                    discarded = invite.state == InviteState::Discarded;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("every Client is told");

    // Each is told it was removed rather than taken for a stranger, and the
    // Invite is one nobody can redeem.
    let stranger = TestServer::start("peers-removed-stranger").await;
    stranger
        .redeem_as(standing, REMOTE)
        .await
        .expect_err("the Invite stands no longer");
    assert!(workstation.client.serving_standing().await.unwrap().enabled);
    workstation.restart().await;
    for removed in [&laptop, &tablet] {
        let mut connection = hostile(removed, &workstation).await;
        assert_eq!(
            connection.health().await.unwrap(),
            StatusCode::UNAUTHORIZED,
            "it stays removed"
        );
    }
    assert!(workstation.client.list_peers().await.unwrap().is_empty());

    let invite = workstation.invite(vec![workstation.way()]).await;
    stranger
        .redeem_as(invite, REMOTE)
        .await
        .expect("Serving goes on, and takes another");
    assert_eq!(workstation.its_peer().await.id, stranger.fingerprint());
    stranger.shutdown().await;
    workstation.shutdown().await;
}

/// A removal fails only where nothing was removed: all that is lost where its
/// tombstone cannot be stored is a Peer being told so after a restart.
#[tokio::test]
async fn a_removal_whose_tombstone_cannot_be_stored_is_made_and_answered_as_made() {
    let workstation = TestServer::start("peers-removed-untold-workstation").await;
    workstation.serve().await;
    let laptop = peer_at_rest(&workstation, "peers-removed-untold-laptop").await;
    let tablet = peer_at_rest(&workstation, "peers-removed-untold-tablet").await;
    let tombstones = workstation.config.data_dir().join("revoked-peers.json");
    if tombstones.exists() {
        std::fs::remove_file(&tombstones).expect("take the tombstones away");
    }
    std::fs::create_dir_all(tombstones.join("in-the-way")).expect("stand in their place");

    workstation
        .client
        .remove_peer(&laptop.fingerprint())
        .await
        .expect("the one is removed");
    let rest = workstation.client.remove_every_peer().await.unwrap();
    assert_eq!(rest.removed, 1);
    assert!(workstation.client.list_peers().await.unwrap().is_empty());
    for removed in [&laptop, &tablet] {
        let mut connection = hostile(removed, &workstation).await;
        assert_eq!(
            connection.health().await.unwrap(),
            StatusCode::UNAUTHORIZED,
            "it is told it was removed while this Server runs"
        );
    }
    assert!(tombstones.is_dir(), "they could not be stored");
    workstation.shutdown().await;
}

#[tokio::test]
async fn removing_every_peer_of_none_still_discards_the_standing_invite() {
    let workstation = TestServer::start("peers-removed-none").await;
    workstation.serve().await;
    let invite = workstation.invite(vec![workstation.way()]).await;
    for invite_discarded in [true, false] {
        assert_eq!(
            workstation.client.remove_every_peer().await.unwrap(),
            PeersRemoved {
                removed: 0,
                invite_discarded
            }
        );
    }
    let laptop = TestServer::start("peers-removed-none-laptop").await;
    laptop
        .redeem_as(invite, REMOTE)
        .await
        .expect_err("the Invite stands no longer");
    laptop.shutdown().await;
    workstation.shutdown().await;
}

#[tokio::test]
async fn turning_serving_off_cuts_a_peer_and_ends_no_pairing() {
    let (mut workstation, laptop) = paired_at_rest("peer-serving-off", relay_timings()).await;
    let mut connection = hostile(&laptop, &workstation).await;
    assert!(workstation.next_told_peers().await.remove(0).connected);

    workstation.stop_serving().await;
    assert!(connection.ended().await);
    let told = workstation.next_told_peers().await;
    assert_eq!(told.len(), 1, "it stays a Peer: {told:?}");
    assert!(!told[0].connected);

    workstation.serve().await;
    let mut connection = hostile(&laptop, &workstation).await;
    assert_eq!(connection.health().await.unwrap(), StatusCode::OK);
    workstation.shutdown().await;
}
