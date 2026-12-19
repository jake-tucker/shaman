//! Authenticated loopback and two-server integration tests for live connection
//! tracking, active primary path attribution, quiet/multiple subscription
//! binding, independent reverse pairings, and refusal of unauthenticated/peer
//! access (`#1278`).

use shaman::protocol::{
    ConnectionDirection, ConnectionWorkState, ServingPathKind, SubscriptionKind,
};
use tokio::time::timeout;

use super::*;

#[tokio::test]
async fn loopback_connectivity_snapshot_and_events_track_live_connections_subscriptions_and_auth() {
    let pair = paired_servers_with_runtime("live-connections-loopback", false, None).await;
    let http = support::loopback_client();

    // 1. Unauthenticated loopback requests to snapshot and events MUST be refused (401).
    let unauth_snap = http
        .get(format!(
            "{}/v1/pairing/connectivity/snapshot",
            pair.connecting.descriptor().base_url
        ))
        .send()
        .await
        .expect("unauthenticated snapshot request");
    assert_eq!(unauth_snap.status(), reqwest::StatusCode::UNAUTHORIZED);

    let unauth_events = http
        .get(format!(
            "{}/v1/pairing/connectivity/events",
            pair.connecting.descriptor().base_url
        ))
        .send()
        .await
        .expect("unauthenticated events request");
    assert_eq!(unauth_events.status(), reqwest::StatusCode::UNAUTHORIZED);

    // 2. A peer attempting to reach loopback-only connectivity endpoints through
    //    the serving boundary MUST be refused.
    let peer_refused = http
        .get(format!(
            "{}/v1/remotes/workstation/v1/pairing/connectivity/snapshot",
            pair.connecting.descriptor().base_url
        ))
        .bearer_auth(&pair.connecting.descriptor().token)
        .send()
        .await
        .expect("peer proxy request");
    assert!(
        peer_refused.status() == reqwest::StatusCode::FORBIDDEN
            || peer_refused.status() == reqwest::StatusCode::NOT_FOUND,
        "peer must never access loopback connectivity snapshot; got {}",
        peer_refused.status()
    );

    // 3. Subscribe to authenticated loopback SSE streams on BOTH connecting (outgoing)
    //    and serving (incoming) servers.
    let connecting_admin = pair.connecting_client.administration();
    let serving_admin = pair.serving_client.administration();
    let mut connecting_stream = connecting_admin
        .local_connectivity_events()
        .await
        .expect("open connecting loopback connectivity events");
    let mut serving_stream = serving_admin
        .local_connectivity_events()
        .await
        .expect("open serving loopback connectivity events");

    let initial_connecting = timeout(PROGRESS_DEADLINE, connecting_stream.next())
        .await
        .expect("initial connecting snapshot arrives")
        .expect("stream open")
        .expect("valid initial snapshot");
    let initial_serving = timeout(PROGRESS_DEADLINE, serving_stream.next())
        .await
        .expect("initial serving snapshot arrives")
        .expect("stream open")
        .expect("valid initial serving snapshot");
    assert!(initial_connecting.revision >= 1);
    assert!(initial_serving.revision >= 1);

    // 4. Open a real quiet SSE subscription (GET /v1/events) AND a second
    //    subscription (GET /v1/session-events) from connecting -> serving via
    //    the paired connection.
    let sub1 = http
        .get(format!(
            "{}/v1/remotes/workstation/v1/session-events",
            pair.connecting.descriptor().base_url
        ))
        .bearer_auth(&pair.connecting.descriptor().token)
        .send()
        .await
        .expect("open first quiet subscription over pairing");
    assert!(sub1.status().is_success());

    let sub2 = http
        .get(format!(
            "{}/v1/remotes/workstation/v1/session-events",
            pair.connecting.descriptor().base_url
        ))
        .bearer_auth(&pair.connecting.descriptor().token)
        .send()
        .await
        .expect("open second simultaneous subscription over pairing");
    assert!(sub2.status().is_success());

    // Connecting side sees an Outgoing DirectTcp connection CarryingWork with 2 subscriptions.
    let mut last_conn_rev = initial_connecting.revision;
    let out_conn = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = connecting_stream
                .next()
                .await
                .expect("connecting stream open")
                .expect("valid connecting update");
            assert!(
                snap.revision > last_conn_rev,
                "revisions must strictly increase"
            );
            last_conn_rev = snap.revision;
            if let Some(conn) = snap.connections.iter().find(|c| {
                c.direction == ConnectionDirection::Outgoing
                    && c.remote_alias.as_deref() == Some("workstation")
                    && c.work_state == ConnectionWorkState::CarryingWork
                    && c.subscriptions.len() >= 2
            }) {
                return conn.clone();
            }
        }
    })
    .await
    .expect("connecting loopback stream observes outgoing connection with 2 subscriptions");
    assert_eq!(
        out_conn.primary.as_ref().map(|p| p.kind),
        Some(ServingPathKind::DirectTcp)
    );
    assert!(
        out_conn
            .subscriptions
            .iter()
            .all(|s| s.kind == SubscriptionKind::GlobalEvents)
    );

    // Serving side independently sees an Incoming DirectTcp connection CarryingWork with 2 subscriptions.
    let mut last_srv_rev = initial_serving.revision;
    let in_conn = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = serving_stream
                .next()
                .await
                .expect("serving stream open")
                .expect("valid serving update");
            assert!(
                snap.revision > last_srv_rev,
                "revisions must strictly increase"
            );
            last_srv_rev = snap.revision;
            if let Some(conn) = snap.connections.iter().find(|c| {
                c.direction == ConnectionDirection::Incoming
                    && c.work_state == ConnectionWorkState::CarryingWork
                    && c.subscriptions.len() >= 2
            }) {
                return conn.clone();
            }
        }
    })
    .await
    .expect("serving loopback stream observes incoming connection with 2 subscriptions");
    assert_eq!(
        in_conn.primary.as_ref().map(|p| p.kind),
        Some(ServingPathKind::DirectTcp)
    );
    // Process-local opaque IDs are independent per process and direction.
    assert_ne!(out_conn.connection_id, in_conn.connection_id);

    // 5. Drop one subscription while keeping the other open -> same connection_id
    //    stays CarryingWork with 1 bound subscription.
    drop(sub2);
    let one_sub = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = connecting_stream
                .next()
                .await
                .expect("connecting stream open")
                .expect("valid connecting update");
            if let Some(conn) = snap
                .connections
                .iter()
                .find(|c| c.connection_id == out_conn.connection_id)
                && conn.subscriptions.len() == 1
            {
                return conn.clone();
            }
        }
    })
    .await
    .expect("outgoing connection drops from 2 subscriptions to 1");
    assert_eq!(one_sub.work_state, ConnectionWorkState::CarryingWork);

    // 6. Drop the last subscription -> connection unbinds its last subscription and
    //    either becomes Idle or disappears on actual closure.
    drop(sub1);
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = connecting_stream
                .next()
                .await
                .expect("connecting stream open")
                .expect("valid connecting update");
            let entry = snap
                .connections
                .iter()
                .find(|c| c.connection_id == out_conn.connection_id);
            if entry.is_none()
                || entry.is_some_and(|c| {
                    c.work_state == ConnectionWorkState::Idle && c.subscriptions.is_empty()
                })
            {
                break;
            }
        }
    })
    .await
    .expect("outgoing connection leaves CarryingWork after last subscription ends");

    // 7. Direct authenticated snapshot endpoint agrees coherently.
    let point_in_time = connecting_admin
        .local_connectivity_snapshot()
        .await
        .expect("fetch point-in-time local connectivity snapshot");
    assert!(
        point_in_time
            .connections
            .iter()
            .all(|c| c.connection_id != out_conn.connection_id
                || (c.work_state == ConnectionWorkState::Idle && c.subscriptions.is_empty()))
    );
}
