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

#[tokio::test]
async fn independent_reverse_pairings_fresh_connection_at_same_address_and_stream_loss_continuity()
{
    let mut pair = paired_servers_with_runtime("live-connections-reverse-fresh", false, None).await;
    let connecting_config_root = tempfile::tempdir().expect("create connecting config directory");
    pair.connecting_config = pair
        .connecting_config
        .with_config_dir(connecting_config_root.path());
    let mut pair = pair.restart_connecting().await;
    let http = support::loopback_client();

    // 1. Enable serving on `connecting` and pair back from `serving` -> `connecting`
    //    so both servers hold independent bidirectional pairings.
    pair.connecting_client
        .mutate_setting(SettingMutation::ServingPort { value: Some(0) })
        .await
        .expect("use ephemeral serving port on connecting server");
    pair.connecting_client
        .mutate_setting(SettingMutation::ServingBindAddress {
            value: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        })
        .await
        .expect("bind connecting serving listener on loopback");
    pair.connecting_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .expect("enable serving on connecting server");
    let connecting_serving_addr = pair
        .connecting
        .serving_address()
        .expect("connecting server has serving address");
    let reverse_invite = pair
        .connecting_client
        .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
            connecting_serving_addr,
        )]))
        .await
        .expect("issue reverse invite");
    pair.serving_client
        .redeem_invite(RedeemInviteRequest {
            invite: reverse_invite.invite,
            name: Some("laptop".to_owned()),
            ways: vec![Way::Direct(connecting_serving_addr)],
            pair_back: false,
        })
        .await
        .expect("redeem reverse invite on serving server");

    let connecting_admin = pair.connecting_client.administration();
    let serving_admin = pair.serving_client.administration();
    let mut connecting_stream = connecting_admin
        .local_connectivity_events()
        .await
        .expect("open connecting loopback SSE stream");
    let _ = timeout(PROGRESS_DEADLINE, connecting_stream.next())
        .await
        .expect("initial snapshot")
        .expect("stream open")
        .expect("valid snapshot");

    // 2. Open concurrent quiet subscriptions in BOTH directions:
    //    forward (`connecting -> workstation`) and independent reverse (`serving -> laptop`).
    let forward_sub = http
        .get(format!(
            "{}/v1/remotes/workstation/v1/session-events",
            pair.connecting.descriptor().base_url
        ))
        .bearer_auth(&pair.connecting.descriptor().token)
        .send()
        .await
        .expect("open forward quiet subscription");
    assert!(forward_sub.status().is_success());

    let reverse_sub = http
        .get(format!(
            "{}/v1/remotes/laptop/v1/session-events",
            pair.serving.descriptor().base_url
        ))
        .bearer_auth(&pair.serving.descriptor().token)
        .send()
        .await
        .expect("open reverse quiet subscription");
    assert!(reverse_sub.status().is_success());

    // `connecting` sees BOTH its Outgoing (`workstation`) and Incoming (`serving`) connections concurrently.
    let (fwd_out, rev_in) = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = connecting_stream
                .next()
                .await
                .expect("stream open")
                .expect("valid update");
            let out_rec = snap.connections.iter().find(|c| {
                c.direction == ConnectionDirection::Outgoing
                    && c.remote_alias.as_deref() == Some("workstation")
                    && c.work_state == ConnectionWorkState::CarryingWork
            });
            let in_rec = snap.connections.iter().find(|c| {
                c.direction == ConnectionDirection::Incoming
                    && c.work_state == ConnectionWorkState::CarryingWork
            });
            if let (Some(o), Some(i)) = (out_rec, in_rec) {
                return (o.clone(), i.clone());
            }
        }
    })
    .await
    .expect("connecting server observes concurrent outgoing and incoming live connections");
    assert_ne!(fwd_out.connection_id, rev_in.connection_id);
    assert_ne!(
        fwd_out.primary.as_ref().unwrap().path_id,
        rev_in.primary.as_ref().unwrap().path_id
    );

    // `serving` independently sees BOTH its Outgoing (`laptop`) and Incoming (`connecting`) connections.
    let srv_snap = serving_admin
        .local_connectivity_snapshot()
        .await
        .expect("fetch serving snapshot");
    let srv_fwd_in = srv_snap
        .connections
        .iter()
        .find(|c| {
            c.direction == ConnectionDirection::Incoming
                && c.work_state == ConnectionWorkState::CarryingWork
        })
        .expect("serving observes incoming forward connection")
        .clone();
    assert!(
        srv_snap.connections.iter().any(|c| {
            c.direction == ConnectionDirection::Outgoing
                && c.remote_alias.as_deref() == Some("laptop")
                && c.work_state == ConnectionWorkState::CarryingWork
        }),
        "serving observes outgoing reverse connection"
    );

    // 3. Close the forward connection and establish a FRESH connection at the exact SAME address:
    //    must mint a brand-new opaque connection_id and path_id on BOTH outbound and inbound while
    //    leaving the independent reverse pairing untouched.
    drop(forward_sub);
    pair.wire.set_online(false).await;
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = connecting_stream
                .next()
                .await
                .expect("stream open")
                .expect("valid update");
            if !snap
                .connections
                .iter()
                .any(|c| c.connection_id == fwd_out.connection_id)
            {
                break;
            }
        }
    })
    .await
    .expect("old forward connection closes when wire drops");

    pair.wire.set_online(true).await;
    let fresh_forward_sub = http
        .get(format!(
            "{}/v1/remotes/workstation/v1/session-events",
            pair.connecting.descriptor().base_url
        ))
        .bearer_auth(&pair.connecting.descriptor().token)
        .send()
        .await
        .expect("open fresh forward subscription at same address");
    assert!(fresh_forward_sub.status().is_success());

    let fresh_fwd_out = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = connecting_stream
                .next()
                .await
                .expect("stream open")
                .expect("valid update");
            if let Some(o) = snap.connections.iter().find(|c| {
                c.direction == ConnectionDirection::Outgoing
                    && c.remote_alias.as_deref() == Some("workstation")
                    && c.work_state == ConnectionWorkState::CarryingWork
            }) {
                // Reverse pairing stayed untouched with its original connection_id!
                assert!(
                    snap.connections
                        .iter()
                        .any(|c| c.connection_id == rev_in.connection_id
                            && c.direction == ConnectionDirection::Incoming),
                    "independent reverse pairing must stay untouched"
                );
                return o.clone();
            }
        }
    })
    .await
    .expect("fresh forward connection appears at same address");
    assert_ne!(
        fresh_fwd_out.connection_id, fwd_out.connection_id,
        "fresh outgoing connection at the same address must get a fresh opaque ID"
    );
    assert_ne!(
        fresh_fwd_out.primary.as_ref().unwrap().path_id,
        fwd_out.primary.as_ref().unwrap().path_id,
        "fresh outgoing connection at the same address must get a fresh path instance ID"
    );

    let srv_snap_after = serving_admin
        .local_connectivity_snapshot()
        .await
        .expect("fetch serving snapshot after fresh connection");
    let srv_fresh_in = srv_snap_after
        .connections
        .iter()
        .find(|c| {
            c.direction == ConnectionDirection::Incoming
                && c.work_state == ConnectionWorkState::CarryingWork
        })
        .expect("serving observes fresh incoming connection");
    assert_ne!(
        srv_fresh_in.connection_id, srv_fwd_in.connection_id,
        "fresh incoming connection at the same address must get a fresh opaque ID"
    );
    assert_ne!(
        srv_fresh_in.primary.as_ref().unwrap().path_id,
        srv_fwd_in.primary.as_ref().unwrap().path_id,
        "fresh incoming connection at the same address must get a fresh path instance ID"
    );

    // 4. Loss of continuity: shutting down the local server terminates the loopback SSE stream cleanly.
    drop(fresh_forward_sub);
    drop(reverse_sub);
    pair.connecting
        .shutdown()
        .await
        .expect("shutdown connecting server");
    timeout(PROGRESS_DEADLINE, async {
        while let Some(Ok(_)) = connecting_stream.next().await {}
    })
    .await
    .expect("loopback connectivity SSE stream ends cleanly on server shutdown");
}
