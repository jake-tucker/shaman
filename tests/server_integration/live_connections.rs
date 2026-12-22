//! Authenticated loopback and two-server integration tests for live connection
//! tracking, active primary path attribution, quiet/multiple subscription
//! binding, independent reverse pairings, and refusal of unauthenticated/peer
//! access (`#1278`).

use shaman::protocol::{
    ConnectionDirection, ConnectionWorkState, LocalConnectivitySnapshot, ServingPathKind,
    SubscriptionKind,
};
use shaman_managed_client::{LocalConnectivityEvent, LocalConnectivityStream};
use tokio::time::timeout;

use super::*;

async fn next_snapshot(stream: &mut LocalConnectivityStream) -> LocalConnectivitySnapshot {
    loop {
        match stream
            .next()
            .await
            .expect("stream open")
            .expect("valid connectivity event")
        {
            LocalConnectivityEvent::Snapshot(s) | LocalConnectivityEvent::Changed(s) => return s,
            LocalConnectivityEvent::Heartbeat(_) => continue,
        }
    }
}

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

    let initial_connecting = timeout(PROGRESS_DEADLINE, next_snapshot(&mut connecting_stream))
        .await
        .expect("initial connecting snapshot arrives");
    let initial_serving = timeout(PROGRESS_DEADLINE, next_snapshot(&mut serving_stream))
        .await
        .expect("initial serving snapshot arrives");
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
            let snap = next_snapshot(&mut connecting_stream).await;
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
            let snap = next_snapshot(&mut serving_stream).await;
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
            let snap = next_snapshot(&mut connecting_stream).await;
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
            let snap = next_snapshot(&mut connecting_stream).await;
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
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        })
        .await
        .expect("redeem reverse invite on serving server");

    let connecting_admin = pair.connecting_client.administration();
    let serving_admin = pair.serving_client.administration();
    let mut connecting_stream = connecting_admin
        .local_connectivity_events()
        .await
        .expect("open connecting loopback SSE stream");
    let _ = timeout(PROGRESS_DEADLINE, next_snapshot(&mut connecting_stream))
        .await
        .expect("initial snapshot");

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
            let snap = next_snapshot(&mut connecting_stream).await;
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
            let snap = next_snapshot(&mut connecting_stream).await;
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
            let snap = next_snapshot(&mut connecting_stream).await;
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

#[tokio::test]
async fn loopback_connectivity_heartbeats_shared_delivery_and_slow_viewer_coalescing() {
    let pair = paired_servers_with(
        "live-connections-fresh-passive",
        PairOptions {
            local_connectivity_heartbeat_interval: Some(Duration::from_millis(40)),
            ..PairOptions::default()
        },
    )
    .await;
    let http = support::loopback_client();
    let connecting_admin = pair.connecting_client.administration();

    // 1. Open TWO concurrent loopback SSE viewers on the same Server -> both
    //    share the initial snapshot assembly and receive the exact same revision.
    let mut viewer1 = connecting_admin
        .local_connectivity_events()
        .await
        .expect("open viewer1 loopback stream");
    let mut viewer2 = connecting_admin
        .local_connectivity_events()
        .await
        .expect("open viewer2 loopback stream");

    let init1 = timeout(PROGRESS_DEADLINE, next_snapshot(&mut viewer1))
        .await
        .expect("viewer1 initial snapshot");
    let init2 = timeout(PROGRESS_DEADLINE, next_snapshot(&mut viewer2))
        .await
        .expect("viewer2 initial snapshot");
    assert_eq!(
        init1.revision, init2.revision,
        "concurrent viewers observing unchanged state must share the exact same revision"
    );

    // 2. Open a quiet subscription and verify BOTH viewers observe it promptly
    //    with actual primary response age populated.
    let sub1 = http
        .get(format!(
            "{}/v1/remotes/workstation/v1/session-events",
            pair.connecting.descriptor().base_url
        ))
        .bearer_auth(&pair.connecting.descriptor().token)
        .send()
        .await
        .expect("open quiet subscription");
    assert!(sub1.status().is_success());

    let snap_after_sub1 = timeout(PROGRESS_DEADLINE, async {
        loop {
            let s = next_snapshot(&mut viewer1).await;
            if s.connections.iter().any(|c| {
                c.direction == ConnectionDirection::Outgoing
                    && c.remote_alias.as_deref() == Some("workstation")
                    && c.work_state == ConnectionWorkState::CarryingWork
            }) {
                return s;
            }
        }
    })
    .await
    .expect("viewer1 observes CarryingWork");

    let conn_before_hb = snap_after_sub1
        .connections
        .iter()
        .find(|c| {
            c.direction == ConnectionDirection::Outgoing
                && c.remote_alias.as_deref() == Some("workstation")
        })
        .expect("outgoing connection present");
    let age_before_hb = conn_before_hb
        .primary
        .as_ref()
        .and_then(|p| p.last_response_age_ms)
        .expect("primary last_response_age_ms must be reported");

    // 3. Receive at least two delivery heartbeats on viewer1 without sending
    //    any peer traffic; verify the heartbeat carries the current revision
    //    and does NOT refresh the primary response age!
    let mut heartbeats = 0usize;
    timeout(PROGRESS_DEADLINE, async {
        while heartbeats < 2 {
            if let LocalConnectivityEvent::Heartbeat(hb) = viewer1
                .next()
                .await
                .expect("stream open")
                .expect("valid event")
            {
                assert_eq!(hb.revision, snap_after_sub1.revision);
                heartbeats += 1;
            }
        }
    })
    .await
    .expect("receive local delivery heartbeats on injected 40ms cadence");

    let snap_after_hb = connecting_admin
        .local_connectivity_snapshot()
        .await
        .expect("passive snapshot after heartbeats");
    let age_after_hb = snap_after_hb
        .connections
        .iter()
        .find(|c| c.connection_id == conn_before_hb.connection_id)
        .and_then(|c| c.primary.as_ref())
        .and_then(|p| p.last_response_age_ms)
        .expect("primary last_response_age_ms still present");
    assert!(
        age_after_hb > age_before_hb,
        "local delivery heartbeats must NEVER refresh primary response age (before={age_before_hb}ms, after={age_after_hb}ms)"
    );

    // 4. Slow viewer coalescing: leave viewer2 unread while performing a burst
    //    of subscription opens/closes. Transport and viewer1 stay unblocked,
    //    and when viewer2 catches up it receives a coherent resnapshot at the
    //    latest revision.
    for _ in 0..4 {
        let burst_sub = http
            .get(format!(
                "{}/v1/remotes/workstation/v1/session-events",
                pair.connecting.descriptor().base_url
            ))
            .bearer_auth(&pair.connecting.descriptor().token)
            .send()
            .await
            .expect("burst subscription");
        assert!(burst_sub.status().is_success());
        drop(burst_sub);
    }
    drop(sub1);

    // Wait for viewer1 to settle at 0 active subscriptions (or closed).
    let settled_rev = timeout(PROGRESS_DEADLINE, async {
        loop {
            let s = next_snapshot(&mut viewer1).await;
            let active_subs: usize = s
                .connections
                .iter()
                .filter(|c| c.direction == ConnectionDirection::Outgoing)
                .map(|c| c.subscriptions.len())
                .sum();
            if active_subs == 0 {
                return s.revision;
            }
        }
    })
    .await
    .expect("viewer1 settles after burst");

    // Now drain slow viewer2 and confirm it coalesces to a coherent snapshot
    // reaching `settled_rev` with 0 active subscriptions (never stuck or OOM).
    let mut saw_resnapshot_event = false;
    timeout(PROGRESS_DEADLINE, async {
        loop {
            match viewer2
                .next()
                .await
                .expect("viewer2 open")
                .expect("valid event")
            {
                LocalConnectivityEvent::Snapshot(s) => {
                    saw_resnapshot_event = true;
                    if s.revision >= settled_rev {
                        let active_subs: usize = s
                            .connections
                            .iter()
                            .filter(|c| c.direction == ConnectionDirection::Outgoing)
                            .map(|c| c.subscriptions.len())
                            .sum();
                        assert_eq!(active_subs, 0);
                        break;
                    }
                }
                LocalConnectivityEvent::Changed(s) => {
                    if s.revision >= settled_rev {
                        let active_subs: usize = s
                            .connections
                            .iter()
                            .filter(|c| c.direction == ConnectionDirection::Outgoing)
                            .map(|c| c.subscriptions.len())
                            .sum();
                        assert_eq!(active_subs, 0);
                        break;
                    }
                }
                LocalConnectivityEvent::Heartbeat(_) => continue,
            }
        }
    })
    .await
    .expect("slow viewer2 coalesces safely to latest coherent revision");
    assert!(
        saw_resnapshot_event,
        "slow viewer2 lagging across coalesced burst must receive a resnapshot event"
    );
}

#[tokio::test]
async fn loopback_connectivity_passive_closed_one_and_two_viewers_and_non_frozen_cache_ages() {
    let pair = paired_servers_with(
        "live-connections-passive-boundary",
        PairOptions {
            local_connectivity_heartbeat_interval: Some(Duration::from_millis(80)),
            ..PairOptions::default()
        },
    )
    .await;
    let http = support::loopback_client();
    let connecting_admin = pair.connecting_client.administration();
    let serving_admin = pair.serving_client.administration();

    // 1. Closed (0 map viewers): baseline passive snapshot on both servers shows
    //    no active session subscriptions and no map-induced dials.
    let baseline_out = connecting_admin
        .local_connectivity_snapshot()
        .await
        .expect("closed baseline outgoing snapshot");
    let baseline_in = serving_admin
        .local_connectivity_snapshot()
        .await
        .expect("closed baseline incoming snapshot");
    let baseline_out_count = baseline_out.connections.len();
    let baseline_in_count = baseline_in.connections.len();

    // 2. One-viewer and two-viewer runs on the idle pairing: opening 1 and then
    //    2 concurrent SSE viewers must start ZERO new connections, probes, dials,
    //    upgrades, recovery, or standby demand.
    let mut viewer1 = connecting_admin
        .local_connectivity_events()
        .await
        .expect("open viewer1");
    let v1_init = timeout(PROGRESS_DEADLINE, next_snapshot(&mut viewer1))
        .await
        .expect("viewer1 initial snapshot");
    assert_eq!(v1_init.connections.len(), baseline_out_count);

    let mut viewer2 = connecting_admin
        .local_connectivity_events()
        .await
        .expect("open viewer2");
    let v2_init = timeout(PROGRESS_DEADLINE, next_snapshot(&mut viewer2))
        .await
        .expect("viewer2 initial snapshot");
    assert_eq!(v2_init.revision, v1_init.revision);
    assert_eq!(v2_init.connections.len(), baseline_out_count);
    assert_eq!(
        serving_admin
            .local_connectivity_snapshot()
            .await
            .expect("serving snapshot after opening 2 viewers")
            .connections
            .len(),
        baseline_in_count,
        "opening 1 and 2 map viewers must not dial or touch the remote server"
    );

    // 3. Open a real paired session stream and verify BOTH viewers receive the
    //    local state change within the 250 ms local display target (`#1280`).
    let sub = http
        .get(format!(
            "{}/v1/remotes/workstation/v1/session-events",
            pair.connecting.descriptor().base_url
        ))
        .bearer_auth(&pair.connecting.descriptor().token)
        .send()
        .await
        .expect("open session stream");
    assert!(sub.status().is_success());
    let change_started = std::time::Instant::now();

    let (v1_live, v2_live) = timeout(PROGRESS_DEADLINE, async {
        let mut s1 = None;
        let mut s2 = None;
        while s1.is_none() || s2.is_none() {
            if s1.is_none() {
                let s = next_snapshot(&mut viewer1).await;
                if s.connections
                    .iter()
                    .any(|c| c.work_state == ConnectionWorkState::CarryingWork)
                {
                    s1 = Some(s);
                }
            }
            if s2.is_none() {
                let s = next_snapshot(&mut viewer2).await;
                if s.connections
                    .iter()
                    .any(|c| c.work_state == ConnectionWorkState::CarryingWork)
                {
                    s2 = Some(s);
                }
            }
        }
        (s1.unwrap(), s2.unwrap())
    })
    .await
    .expect("both viewers observe CarryingWork");
    let delivery_elapsed = change_started.elapsed();
    assert!(
        delivery_elapsed <= shaman::protocol::DEFAULT_LOCAL_DISPLAY_TARGET,
        "local state change to SSE delivery must meet 250 ms target; took {delivery_elapsed:?}"
    );
    assert_eq!(v1_live.server_epoch, v2_live.server_epoch);
    assert!(v1_live.server_epoch > 0);

    // 4. Cached snapshot age freshness (Finding #1): without any new connection
    //    changes, wait 60 ms and open a 3rd SSE viewer + fetch a snapshot. Both
    //    reuse the cached revision while advancing `last_response_age_ms` rather
    //    than returning a frozen cached age!
    let age_before = v1_live
        .connections
        .iter()
        .find(|c| c.direction == ConnectionDirection::Outgoing)
        .and_then(|c| c.primary.as_ref())
        .and_then(|p| p.last_response_age_ms)
        .expect("outgoing primary last_response_age_ms present");
    tokio::time::sleep(Duration::from_millis(80)).await;
    let mut viewer3 = connecting_admin
        .local_connectivity_events()
        .await
        .expect("open viewer3 after elapsed time");
    let v3_init = timeout(PROGRESS_DEADLINE, next_snapshot(&mut viewer3))
        .await
        .expect("viewer3 initial snapshot");
    assert_eq!(
        v3_init.revision, v1_live.revision,
        "unchanged state shares revision across viewers"
    );
    let age_after = v3_init
        .connections
        .iter()
        .find(|c| c.direction == ConnectionDirection::Outgoing)
        .and_then(|c| c.primary.as_ref())
        .and_then(|p| p.last_response_age_ms)
        .expect("viewer3 primary last_response_age_ms present");
    assert!(
        age_after > age_before,
        "rebuilt snapshot must advance ages honestly rather than serving frozen ages (before={age_before}ms, after={age_after}ms)"
    );

    // Now send an actual paired request (no structural connection/subscription
    // change) and immediately fetch a snapshot: revision stays shared while
    // `last_response_age_ms` refreshes from the real transport response (#1280).
    let live_req = http
        .get(format!(
            "{}/v1/remotes/workstation/v1/sessions",
            pair.connecting.descriptor().base_url
        ))
        .bearer_auth(&pair.connecting.descriptor().token)
        .send()
        .await
        .expect("send real paired request");
    assert!(live_req.status().is_success());
    let snap_after_real_resp = connecting_admin
        .local_connectivity_snapshot()
        .await
        .expect("snapshot after real paired response");
    assert_eq!(
        snap_after_real_resp.revision, v1_live.revision,
        "non-structural request preserves shared revision"
    );
    let age_after_real_resp = snap_after_real_resp
        .connections
        .iter()
        .find(|c| c.direction == ConnectionDirection::Outgoing)
        .and_then(|c| c.primary.as_ref())
        .and_then(|p| p.last_response_age_ms)
        .expect("outgoing primary last_response_age_ms present after real response");
    assert!(
        age_after_real_resp < age_after,
        "real transport response must refresh rebuilt last_response_age_ms even without a structural sequence bump (before={age_after}ms, after={age_after_real_resp}ms)"
    );

    // Incoming HTTP/2 connection reports complete negative backup evidence
    // (no multipath standby mechanism on HTTP/2; #1279).
    let srv_live = serving_admin
        .local_connectivity_snapshot()
        .await
        .expect("serving live snapshot");
    let incoming_conn = srv_live
        .connections
        .iter()
        .find(|c| c.direction == ConnectionDirection::Incoming)
        .expect("incoming live connection present");
    assert_eq!(
        incoming_conn.backup_evidence,
        shaman::protocol::BackupEvidence::Complete,
        "incoming HTTP/2 connection reports complete negative backup evidence"
    );

    // 5. Closing the last active session while 3 SSE map viewers remain open
    //    still releases active work/viewing demand immediately.
    drop(sub);
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let s = next_snapshot(&mut viewer1).await;
            let active_subs: usize = s
                .connections
                .iter()
                .filter(|c| c.direction == ConnectionDirection::Outgoing)
                .map(|c| c.subscriptions.len())
                .sum();
            if active_subs == 0 {
                break;
            }
        }
    })
    .await
    .expect("closing last session releases active subscription even while map viewers stay open");
}

#[tokio::test]
async fn loopback_connectivity_history_records_changes_while_map_closed_and_clears_on_removal() {
    use shaman::protocol::ConnectivityTransitionKind;

    let pair = paired_servers_with_runtime("live-connections-history-closed", false, None).await;
    let http = support::loopback_client();

    // 1. Do NOT open any loopback connectivity SSE stream (map is closed).
    //    Establish a real paired connection via a quiet subscription, then close it.
    let sub = http
        .get(format!(
            "{}/v1/remotes/workstation/v1/session-events",
            pair.connecting.descriptor().base_url
        ))
        .bearer_auth(&pair.connecting.descriptor().token)
        .send()
        .await
        .expect("open paired subscription while map is closed");
    assert!(sub.status().is_success());

    // Trigger an explicit local connectivity check while map is still closed.
    let check_resp = http
        .post(format!(
            "{}/v1/pairing/remotes/workstation/health?diagnostic=true",
            pair.connecting.descriptor().base_url
        ))
        .bearer_auth(&pair.connecting.descriptor().token)
        .send()
        .await
        .expect("run explicit check while map is closed");
    assert!(check_resp.status().is_success());

    // 2. Now open the map by fetching a loopback connectivity snapshot on both sides.
    let connecting_admin = pair.connecting_client.administration();
    let serving_admin = pair.serving_client.administration();
    let connecting_snap = connecting_admin
        .local_connectivity_snapshot()
        .await
        .expect("fetch connecting snapshot after closed-map activity");
    let remote_snap = connecting_snap
        .remotes
        .iter()
        .find(|r| r.remote == "workstation")
        .expect("workstation remote snapshot present");
    assert!(
        remote_snap
            .history
            .iter()
            .any(|e| e.transition == ConnectivityTransitionKind::Connected
                && e.connection_id.is_some()),
        "outgoing connection establishment must be recorded while map was closed: {:?}",
        remote_snap.history
    );
    assert!(
        remote_snap.history.iter().any(|e| e.transition
            == ConnectivityTransitionKind::CheckCompleted
            && e.connection_id.is_none()),
        "explicit local check completion must be recorded while map was closed: {:?}",
        remote_snap.history
    );
    assert!(
        !remote_snap.redacted_history_copy.contains("workstation")
            && !remote_snap.redacted_history_copy.contains("127.0.0.1"),
        "redacted history copy must exclude names and addresses: {}",
        remote_snap.redacted_history_copy
    );

    let serving_snap = serving_admin
        .local_connectivity_snapshot()
        .await
        .expect("fetch serving snapshot after closed-map activity");
    assert!(
        serving_snap.incoming_history.iter().any(|peer| {
            peer.history.iter().any(|e| {
                e.transition == ConnectivityTransitionKind::Connected && e.connection_id.is_some()
            })
        }),
        "incoming connection establishment must be recorded while map was closed: {:?}",
        serving_snap.incoming_history
    );

    // 3. Removing the outgoing remote clears its history immediately — and re-pairing
    //    under the exact same remote name must start with clean history (no pre-removal events).
    drop(sub);
    let remove_resp = http
        .delete(format!(
            "{}/v1/pairing/remotes/workstation",
            pair.connecting.descriptor().base_url
        ))
        .bearer_auth(&pair.connecting.descriptor().token)
        .send()
        .await
        .expect("remove workstation remote");
    assert!(remove_resp.status().is_success());

    let after_remove = connecting_admin
        .local_connectivity_snapshot()
        .await
        .expect("fetch connecting snapshot after removal");
    assert!(
        after_remove
            .remotes
            .iter()
            .all(|r| r.remote != "workstation"),
        "removed remote and its history must be cleared immediately"
    );

    let serving_addr = pair
        .serving
        .serving_address()
        .expect("serving server has serving address");
    let repair_invite = pair
        .serving_client
        .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
            serving_addr,
        )]))
        .await
        .expect("issue fresh invite for re-pairing");
    pair.connecting_client
        .redeem_invite(RedeemInviteRequest {
            invite: repair_invite.invite,
            name: Some("workstation".to_owned()),
            ways: vec![Way::Direct(serving_addr)],
            pair_back: false,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        })
        .await
        .expect("re-pair workstation under the same name");

    let after_repair = connecting_admin
        .local_connectivity_snapshot()
        .await
        .expect("fetch connecting snapshot after re-pairing");
    let repaired_remote = after_repair
        .remotes
        .iter()
        .find(|r| r.remote == "workstation")
        .expect("re-paired workstation remote present");
    assert!(
        !repaired_remote
            .history
            .iter()
            .any(|e| e.transition == ConnectivityTransitionKind::CheckCompleted),
        "re-paired remote must not retain pre-removal history: {:?}",
        repaired_remote.history
    );

    // 4. Revoking an incoming peer clears its incoming history immediately.
    let sub2 = http
        .get(format!(
            "{}/v1/remotes/workstation/v1/session-events",
            pair.connecting.descriptor().base_url
        ))
        .bearer_auth(&pair.connecting.descriptor().token)
        .send()
        .await
        .expect("open paired subscription after re-pair");
    assert!(sub2.status().is_success());

    let serving_before_revoke = serving_admin
        .local_connectivity_snapshot()
        .await
        .expect("fetch serving snapshot before peer revocation");
    let enrolled_peer_id = serving_before_revoke
        .incoming_history
        .first()
        .map(|p| p.peer_id.clone())
        .expect("serving recorded incoming history for enrolled peer");

    drop(sub2);
    let revoke_resp = http
        .delete(format!(
            "{}/v1/pairing/peers/{enrolled_peer_id}",
            pair.serving.descriptor().base_url
        ))
        .bearer_auth(&pair.serving.descriptor().token)
        .send()
        .await
        .expect("revoke incoming peer");
    assert!(revoke_resp.status().is_success());

    let serving_after_revoke = serving_admin
        .local_connectivity_snapshot()
        .await
        .expect("fetch serving snapshot after peer revocation");
    assert!(
        serving_after_revoke
            .incoming_history
            .iter()
            .all(|p| p.peer_id != enrolled_peer_id),
        "revoked peer's incoming history must be cleared immediately: {:?}",
        serving_after_revoke.incoming_history
    );

    // 5. Replacing a server's local identity clears all retained connectivity history.
    let check_before_rotate = http
        .post(format!(
            "{}/v1/pairing/remotes/workstation/health?diagnostic=true",
            pair.connecting.descriptor().base_url
        ))
        .bearer_auth(&pair.connecting.descriptor().token)
        .send()
        .await
        .expect("record check before identity replacement");
    let _ = check_before_rotate.status();

    let rotate_resp = http
        .post(format!(
            "{}/v1/server/identity/rotate",
            pair.connecting.descriptor().base_url
        ))
        .bearer_auth(&pair.connecting.descriptor().token)
        .json(&serde_json::json!({}))
        .send()
        .await
        .expect("rotate connecting server identity");
    assert!(
        rotate_resp.status().is_success(),
        "identity rotation must succeed: {}",
        rotate_resp.status()
    );

    let after_rotate = connecting_admin
        .local_connectivity_snapshot()
        .await
        .expect("fetch connecting snapshot after identity replacement");
    assert!(
        after_rotate.remotes.is_empty() && after_rotate.incoming_history.is_empty(),
        "identity replacement must clear all pairings and retained history: {after_rotate:?}"
    );
}

#[tokio::test]
async fn tailscale_address_match_passive_correlation_opt_out_denied_and_redaction() {
    use shaman::protocol::{SettingMutation, TailscaleStatusStanding};
    use shaman::server::{ServerTimings, SharedTailscaleStatusProvider, spawn_with_timings};
    use shaman::tailscale::{TailscaleStatusProvider, TailscaleStatusReadError};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    struct ScriptedTailscaleProvider {
        reads: AtomicUsize,
        response: Mutex<Result<String, TailscaleStatusReadError>>,
    }

    impl TailscaleStatusProvider for ScriptedTailscaleProvider {
        fn read_status(
            &self,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<String, TailscaleStatusReadError>>
                    + Send
                    + '_,
            >,
        > {
            self.reads.fetch_add(1, Ordering::AcqRel);
            let res = self.response.lock().unwrap().clone();
            Box::pin(async move { res })
        }
    }

    let initial_json = r#"{
        "BackendState": "Running",
        "CurrentTailnet": {"Name": "corp-secret.ts.net"},
        "Self": {"ID": "self-1", "PublicKey": "nodekey:self1", "TailscaleIPs": ["100.64.0.1"]},
        "Peer": {
            "nodekey:peer1": {
                "ID": "peer-1",
                "HostName": "secret-workstation-name",
                "DNSName": "secret-workstation.corp-secret.ts.net.",
                "TailscaleIPs": ["127.0.0.1"]
            },
            "nodekey:unrelated": {
                "ID": "peer-2",
                "HostName": "secret-unrelated-nas",
                "TailscaleIPs": ["100.80.0.99"]
            }
        }
    }"#
    .to_owned();

    let provider = Arc::new(ScriptedTailscaleProvider {
        reads: AtomicUsize::new(0),
        response: Mutex::new(Ok(initial_json)),
    });

    // Spawn a real server with bounded Tailscale refresh interval (long enough
    // that opening the map clearly adds ZERO extra reads).
    let state_dir = tempfile::tempdir().expect("state dir");
    let data_dir = tempfile::tempdir().expect("data dir");
    let config_dir = tempfile::tempdir().expect("config dir");
    let config = ServerConfig::new(state_dir.path(), "tailscale-passive-boundary")
        .expect("server config")
        .with_data_dir(data_dir.path())
        .with_config_dir(config_dir.path());
    let timings = ServerTimings {
        tailscale_refresh_interval: Duration::from_secs(60),
        tailscale_sample_ttl: Duration::from_secs(120),
        tailscale_provider: Some(SharedTailscaleStatusProvider(Arc::clone(&provider) as _)),
        ..ServerTimings::default()
    };
    let _server = spawn_with_timings(config, timings)
        .await
        .expect("spawn server with scripted Tailscale provider");
    let client = ManagedClient::connect(
        ManagedClientConfig::new(state_dir.path(), "tailscale-passive-boundary")
            .expect("client config"),
    )
    .await
    .expect("attach managed client");
    let admin = client.administration();

    // Wait for the initial bounded background read (while NO map is open).
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = admin.local_connectivity_snapshot().await.expect("snapshot");
            if snap.tailscale_status == TailscaleStatusStanding::Available {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("initial bounded Tailscale read completes independently of map visibility");

    let reads_before_open = provider.reads.load(Ordering::Acquire);
    assert_eq!(reads_before_open, 1);

    // Opening 2 concurrent SSE map viewers + fetching snapshots must start ZERO
    // additional Tailscale CLI reads/commands/lookups (#1288).
    let mut viewer1 = admin
        .local_connectivity_events()
        .await
        .expect("open viewer1");
    let mut viewer2 = admin
        .local_connectivity_events()
        .await
        .expect("open viewer2");
    let snap1 = timeout(PROGRESS_DEADLINE, next_snapshot(&mut viewer1))
        .await
        .expect("viewer1 initial snapshot");
    let snap2 = timeout(PROGRESS_DEADLINE, next_snapshot(&mut viewer2))
        .await
        .expect("viewer2 initial snapshot");
    let snap_http = admin
        .local_connectivity_snapshot()
        .await
        .expect("http snapshot");
    assert_eq!(snap1.tailscale_status, TailscaleStatusStanding::Available);
    assert_eq!(snap2.tailscale_status, TailscaleStatusStanding::Available);
    assert_eq!(
        provider.reads.load(Ordering::Acquire),
        reads_before_open,
        "opening map viewers and fetching snapshots must start zero Tailscale commands"
    );

    // Verify redaction: serialized snapshot contains zero peer names, IPs, or tailnet names.
    let raw_json = serde_json::to_string(&snap_http).expect("serialize snapshot");
    assert!(!raw_json.contains("corp-secret.ts.net"));
    assert!(!raw_json.contains("secret-workstation"));
    assert!(!raw_json.contains("secret-unrelated-nas"));
    assert!(!raw_json.contains("100.80.0.99"));
    assert!(!raw_json.contains("127.0.0.1"));

    // Opt-out mid-view via mutate_setting: immediately transitions to Disabled
    // on SSE + snapshot and performs zero further reads.
    client
        .mutate_setting(SettingMutation::NetworkMapTailscale { value: Some(false) })
        .await
        .expect("opt out of Tailscale");

    let disabled_snap = timeout(PROGRESS_DEADLINE, async {
        loop {
            let s = next_snapshot(&mut viewer1).await;
            if s.tailscale_status == TailscaleStatusStanding::Disabled {
                return s;
            }
        }
    })
    .await
    .expect("SSE immediately publishes Disabled standing on opt-out");
    assert!(disabled_snap.tailscale_sample_age_ms.is_none());
    assert_eq!(provider.reads.load(Ordering::Acquire), reads_before_open);

    // Switch provider to Denied and re-enable: SSE publishes Denied without leaking raw errors.
    *provider.response.lock().unwrap() = Err(TailscaleStatusReadError::Denied);
    client
        .mutate_setting(SettingMutation::NetworkMapTailscale { value: Some(true) })
        .await
        .expect("re-enable Tailscale");

    let denied_snap = timeout(PROGRESS_DEADLINE, async {
        loop {
            let s = next_snapshot(&mut viewer1).await;
            if s.tailscale_status == TailscaleStatusStanding::Denied {
                return s;
            }
        }
    })
    .await
    .expect("SSE publishes Denied standing when status access is denied");
    assert!(denied_snap.tailscale_sample_age_ms.is_none());
}

#[tokio::test]
async fn tailscale_live_connection_match_closure_wake_without_lan_discovery_and_open_vs_closed() {
    use shaman::protocol::{
        IssueInviteRequest, RedeemInviteRequest, SettingMutation, TailscaleStatusStanding, Way,
    };
    use shaman::server::{
        ServerTimings, SharedTailscaleStatusProvider, SharedWakeClock, spawn_with_timings,
    };
    use shaman::tailscale::{TailscaleStatusProvider, TailscaleStatusReadError};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    };

    struct CountingProvider {
        reads: AtomicUsize,
        json: Mutex<String>,
        /// Set as the Server reads the clock and finds the wake. Reads after
        /// it go unanswered: a refresh would replace the stale standing within
        /// milliseconds, before a viewer is sure to have been sent it.
        woken: Arc<AtomicBool>,
    }

    impl TailscaleStatusProvider for CountingProvider {
        fn read_status(
            &self,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<String, TailscaleStatusReadError>>
                    + Send
                    + '_,
            >,
        > {
            self.reads.fetch_add(1, Ordering::AcqRel);
            if self.woken.load(Ordering::Acquire) {
                return Box::pin(std::future::pending());
            }
            let body = self.json.lock().unwrap().clone();
            Box::pin(async move { Ok(body) })
        }
    }

    // Synthetic Tailscale status where 127.0.0.1 is a unique peer IP beside an
    // unrelated tailnet peer whose IP must be discarded upon ingest.
    let status_json = r#"{
        "BackendState": "Running",
        "CurrentTailnet": {"Name": "corp-live.ts.net"},
        "Self": {"ID": "self-live", "PublicKey": "nodekey:selflive", "TailscaleIPs": ["100.64.0.1"]},
        "Peer": {
            "nodekey:studio": {
                "ID": "peer-studio",
                "HostName": "secret-studio-tailscale-name",
                "TailscaleIPs": ["127.0.0.1"]
            },
            "nodekey:unrelated": {
                "ID": "peer-unrelated",
                "HostName": "secret-nas-unrelated",
                "TailscaleIPs": ["100.80.0.99"]
            }
        }
    }"#
    .to_owned();

    let woken = Arc::new(AtomicBool::new(false));
    let provider = Arc::new(CountingProvider {
        reads: AtomicUsize::new(0),
        json: Mutex::new(status_json),
        woken: Arc::clone(&woken),
    });

    // Injectable wall+monotonic wake clock for testing wake invalidation when
    // `enable_lan_discovery == false` (#1288).
    let base_wall = std::time::SystemTime::now();
    let base_mono = std::time::Instant::now();
    let wall_jump_secs = Arc::new(AtomicU64::new(0));
    let wake_jump = Arc::clone(&wall_jump_secs);
    let wake_clock = SharedWakeClock(Arc::new(move || {
        let elapsed = base_mono.elapsed();
        let jump = Duration::from_secs(wake_jump.load(Ordering::Acquire));
        woken.store(!jump.is_zero(), Ordering::Release);
        (base_wall + elapsed + jump, base_mono + elapsed)
    }));

    // 1. Spawn real serving and connecting servers with `enable_lan_discovery: false`.
    let srv_state = tempfile::tempdir().unwrap();
    let srv_data = tempfile::tempdir().unwrap();
    let srv_cfg = tempfile::tempdir().unwrap();
    let serving_config = ServerConfig::new(srv_state.path(), "ts-live-serving")
        .unwrap()
        .with_data_dir(srv_data.path())
        .with_config_dir(srv_cfg.path());
    let serving = spawn_with_timings(
        serving_config,
        ServerTimings {
            enable_lan_discovery: false,
            allow_loopback_direct_ways: true,
            ..ServerTimings::default()
        },
    )
    .await
    .expect("spawn serving server");
    let mut serving_client = ManagedClient::connect(
        ManagedClientConfig::new(srv_state.path(), "ts-live-serving").unwrap(),
    )
    .await
    .expect("attach serving client");
    receive_initial_state(&mut serving_client).await;
    serving_client
        .mutate_setting(SettingMutation::ServingPort { value: Some(0) })
        .await
        .unwrap();
    serving_client
        .mutate_setting(SettingMutation::ServingBindAddress {
            value: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        })
        .await
        .unwrap();
    serving_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .unwrap();
    let serving_addr = timeout(PROGRESS_DEADLINE, async {
        loop {
            if let Some(addr) = serving.serving_address() {
                return addr;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("serving address bound");

    let conn_state = tempfile::tempdir().unwrap();
    let conn_data = tempfile::tempdir().unwrap();
    let conn_cfg = tempfile::tempdir().unwrap();
    let connecting_config = ServerConfig::new(conn_state.path(), "ts-live-connecting")
        .unwrap()
        .with_data_dir(conn_data.path())
        .with_config_dir(conn_cfg.path());
    let connecting = spawn_with_timings(
        connecting_config,
        ServerTimings {
            enable_lan_discovery: false,
            allow_loopback_direct_ways: true,
            tailscale_refresh_interval: Duration::from_millis(35),
            tailscale_sample_ttl: Duration::from_secs(60),
            tailscale_provider: Some(SharedTailscaleStatusProvider(Arc::clone(&provider) as _)),
            tailscale_wake_poll_interval: Duration::from_millis(20),
            tailscale_wake_clock: Some(wake_clock),
            ..ServerTimings::default()
        },
    )
    .await
    .expect("spawn connecting server");
    let mut connecting_client = ManagedClient::connect(
        ManagedClientConfig::new(conn_state.path(), "ts-live-connecting").unwrap(),
    )
    .await
    .expect("attach connecting client");
    receive_initial_state(&mut connecting_client).await;

    // Pair connecting -> serving over loopback Direct TCP.
    let invite = serving_client
        .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
            serving_addr,
        )]))
        .await
        .expect("issue invite");
    connecting_client
        .redeem_invite(RedeemInviteRequest {
            invite: invite.invite,
            name: Some("workstation".to_owned()),
            ways: vec![Way::Direct(serving_addr)],
            pair_back: false,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        })
        .await
        .expect("redeem invite");

    // 2. Establish a real live paired connection while 0 map viewers are open.
    let http = support::loopback_client();
    let sub = http
        .get(format!(
            "{}/v1/remotes/workstation/v1/session-events",
            connecting.descriptor().base_url
        ))
        .bearer_auth(&connecting.descriptor().token)
        .send()
        .await
        .expect("open live paired subscription");
    assert!(sub.status().is_success());

    let admin = connecting_client.administration();
    let matched_snap = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = admin.local_connectivity_snapshot().await.expect("snapshot");
            let has_match = snap.connections.iter().any(|c| {
                c.direction == ConnectionDirection::Outgoing
                    && c.primary
                        .as_ref()
                        .and_then(|p| p.tailscale_match.as_ref())
                        .is_some_and(|m| !m.relay_local_leg_only)
            });
            if has_match {
                return snap;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("real live outgoing TCP connection receives Tailscale Address match");
    assert_eq!(
        matched_snap.tailscale_status,
        TailscaleStatusStanding::Available
    );
    assert_eq!(matched_snap.tailscale_sample_ttl_ms, Some(60_000));
    let baseline_conn_count = matched_snap.connections.len();
    let baseline_subs: usize = matched_snap
        .connections
        .iter()
        .map(|c| c.subscriptions.len())
        .sum();
    assert_eq!(baseline_subs, 1);

    // Verify redaction on the matched snapshot (zero peer names/IPs/tailnet names).
    let raw_matched = serde_json::to_string(&matched_snap).unwrap();
    assert!(!raw_matched.contains("corp-live.ts.net"));
    assert!(!raw_matched.contains("secret-studio-tailscale-name"));
    assert!(!raw_matched.contains("secret-nas-unrelated"));
    assert!(!raw_matched.contains("100.80.0.99"));

    // 3. Open 1 and 2 concurrent SSE map viewers: connection count and active
    //    subscriptions stay identical to the closed-map baseline.
    let mut viewer1 = admin.local_connectivity_events().await.expect("viewer1");
    let v1 = timeout(PROGRESS_DEADLINE, next_snapshot(&mut viewer1))
        .await
        .expect("viewer1 snapshot");
    let mut viewer2 = admin.local_connectivity_events().await.expect("viewer2");
    let v2 = timeout(PROGRESS_DEADLINE, next_snapshot(&mut viewer2))
        .await
        .expect("viewer2 snapshot");
    assert_eq!(v1.connections.len(), baseline_conn_count);
    assert_eq!(v2.connections.len(), baseline_conn_count);
    assert_eq!(
        v2.connections
            .iter()
            .map(|c| c.subscriptions.len())
            .sum::<usize>(),
        baseline_subs
    );
    assert_eq!(
        serving_client
            .administration()
            .local_connectivity_snapshot()
            .await
            .expect("serving snapshot")
            .connections
            .len(),
        1,
        "opening 2 map viewers must not create additional connections or alter lifetimes"
    );

    // 4. Simulate a system wake jump (+60s wall clock) with `enable_lan_discovery == false`:
    //    Tailscale evidence MUST immediately invalidate to Stale and clear `tailscale_match` (#1288).
    wall_jump_secs.store(60, Ordering::Release);
    let stale_after_wake = timeout(PROGRESS_DEADLINE, async {
        loop {
            let s = next_snapshot(&mut viewer1).await;
            if s.tailscale_status == TailscaleStatusStanding::Stale {
                return s;
            }
        }
    })
    .await
    .expect("wake invalidates Tailscale status even with enable_lan_discovery = false");
    assert!(
        stale_after_wake.connections.iter().all(|c| c
            .primary
            .as_ref()
            .is_none_or(|p| p.tailscale_match.is_none())),
        "wake invalidation must clear derived tailscale_match on all live connections"
    );

    // 5. Closing the connection via remote removal clears the matched connection cleanly.
    drop(sub);
    let remove = http
        .delete(format!(
            "{}/v1/pairing/remotes/workstation",
            connecting.descriptor().base_url
        ))
        .bearer_auth(&connecting.descriptor().token)
        .send()
        .await
        .expect("remove workstation remote");
    assert!(remove.status().is_success());
    let after_close = timeout(PROGRESS_DEADLINE, async {
        loop {
            let s = next_snapshot(&mut viewer1).await;
            if s.connections.is_empty() {
                return s;
            }
        }
    })
    .await
    .expect("closing/removing paired remote clears live matched connection");
    assert!(after_close.connections.is_empty());
}

#[tokio::test]
async fn tailscale_derp_transition_keeps_shaman_direct_and_status_failure_keeps_live_connection() {
    use shaman::protocol::{
        IssueInviteRequest, RedeemInviteRequest, SettingMutation, TailscaleAttribution,
        TailscalePeerCarrier, TailscaleRouteKind, TailscaleStatusStanding, Way,
    };
    use shaman::server::{
        ServerTimings, SharedTailscaleRouteInspector, SharedTailscaleStatusProvider,
        spawn_with_timings,
    };
    use shaman::tailscale::{
        LocalRouteCorroboration, TailscaleRouteInspector, TailscaleStatusProvider,
        TailscaleStatusReadError,
    };
    use std::sync::{Arc, Mutex};

    struct SwitchableProvider {
        response: Mutex<Result<String, TailscaleStatusReadError>>,
    }

    impl TailscaleStatusProvider for SwitchableProvider {
        fn read_status(
            &self,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<String, TailscaleStatusReadError>>
                    + Send
                    + '_,
            >,
        > {
            let res = self.response.lock().unwrap().clone();
            Box::pin(async move { res })
        }
    }

    struct FixedRouteInspector(LocalRouteCorroboration);

    impl TailscaleRouteInspector for FixedRouteInspector {
        fn inspect_route(
            &self,
            _remote_ip: std::net::IpAddr,
            _self_tailscale_ips: &[std::net::IpAddr],
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = LocalRouteCorroboration> + Send + '_>>
        {
            let corrob = self.0;
            Box::pin(async move { corrob })
        }
    }

    // Start with active peer reporting simultaneous UDP + DERP evidence.
    let initial_udp_and_derp = r#"{
        "BackendState": "Running",
        "CurrentTailnet": {"Name": "corp-derp.ts.net"},
        "Self": {"ID": "self-derp", "PublicKey": "nodekey:selfderp", "TailscaleIPs": ["100.64.0.1"]},
        "Peer": {
            "nodekey:studio": {
                "ID": "peer-studio",
                "HostName": "secret-studio",
                "TailscaleIPs": ["127.0.0.1"],
                "Active": true,
                "Online": true,
                "CurAddr": "198.51.100.2:41641",
                "Relay": "sfo",
                "PeerRelay": ""
            }
        }
    }"#
    .to_owned();

    let provider = Arc::new(SwitchableProvider {
        response: Mutex::new(Ok(initial_udp_and_derp)),
    });

    // Spawn serving server with direct TCP listener.
    let serving_state = tempfile::tempdir().expect("serving state");
    let serving_data = tempfile::tempdir().expect("serving data");
    let serving_config_dir = tempfile::tempdir().expect("serving config");
    let serving_cfg = ServerConfig::new(serving_state.path(), "ts-derp-serving")
        .expect("serving config")
        .with_data_dir(serving_data.path())
        .with_config_dir(serving_config_dir.path());
    let serving = spawn_with_timings(
        serving_cfg,
        ServerTimings {
            enable_lan_discovery: false,
            allow_loopback_direct_ways: true,
            ..ServerTimings::default()
        },
    )
    .await
    .expect("spawn serving server");
    let mut serving_client = ManagedClient::connect(
        ManagedClientConfig::new(serving_state.path(), "ts-derp-serving").expect("client cfg"),
    )
    .await
    .expect("attach serving client");
    receive_initial_state(&mut serving_client).await;
    serving_client
        .mutate_setting(SettingMutation::ServingPort { value: Some(0) })
        .await
        .expect("set serving port");
    serving_client
        .mutate_setting(SettingMutation::ServingBindAddress {
            value: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        })
        .await
        .expect("set serving bind");
    serving_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .expect("enable serving");

    let serving_addr = timeout(PROGRESS_DEADLINE, async {
        loop {
            if let Some(addr) = serving.serving_address() {
                return addr;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("serving listener ready");

    // Spawn connecting server with fast Tailscale refresh cadence.
    let conn_state = tempfile::tempdir().expect("conn state");
    let conn_data = tempfile::tempdir().expect("conn data");
    let conn_config_dir = tempfile::tempdir().expect("conn config");
    let conn_cfg = ServerConfig::new(conn_state.path(), "ts-derp-connecting")
        .expect("conn config")
        .with_data_dir(conn_data.path())
        .with_config_dir(conn_config_dir.path());
    let connecting = spawn_with_timings(
        conn_cfg,
        ServerTimings {
            enable_lan_discovery: false,
            allow_loopback_direct_ways: true,
            tailscale_refresh_interval: Duration::from_millis(40),
            tailscale_sample_ttl: Duration::from_secs(60),
            tailscale_provider: Some(SharedTailscaleStatusProvider(Arc::clone(&provider) as _)),
            tailscale_route_inspector: Some(SharedTailscaleRouteInspector(Arc::new(
                FixedRouteInspector(LocalRouteCorroboration::MatchesTailscaleTunnel),
            ))),
            ..ServerTimings::default()
        },
    )
    .await
    .expect("spawn connecting server");
    let mut conn_client = ManagedClient::connect(
        ManagedClientConfig::new(conn_state.path(), "ts-derp-connecting").expect("conn client cfg"),
    )
    .await
    .expect("attach connecting client");
    receive_initial_state(&mut conn_client).await;
    let admin = conn_client.administration();

    let invite = serving_client
        .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
            serving_addr,
        )]))
        .await
        .expect("issue invite");
    conn_client
        .redeem_invite(RedeemInviteRequest::unreviewed(
            invite.invite,
            Some("workstation".to_owned()),
            vec![Way::Direct(serving_addr)],
            false,
        ))
        .await
        .expect("redeem invite");

    // Hold a real live direct connection open via a remote event subscription.
    let http = support::loopback_client();
    let _sub = http
        .get(format!(
            "{}/v1/remotes/workstation/v1/session-events",
            connecting.descriptor().base_url
        ))
        .bearer_auth(&connecting.descriptor().token)
        .send()
        .await
        .expect("subscribe remote events");
    let mut viewer = admin.local_connectivity_events().await.expect("viewer");

    // 1. Wait for active peer status with simultaneous UDP + DERP evidence.
    //    Local socket is 127.0.0.1 != Self.TailscaleIPs (100.64.0.1), so
    //    attribution stays AddressMatch (never falsely upgraded without local
    //    Tailscale socket corroboration!).
    let initial = timeout(PROGRESS_DEADLINE, async {
        loop {
            let s = next_snapshot(&mut viewer).await;
            if let Some(conn) = s.connections.iter().find(|c| {
                c.remote_alias.as_deref() == Some("workstation")
                    && c.primary
                        .as_ref()
                        .and_then(|p| p.tailscale_match.as_ref())
                        .is_some_and(|m| m.peer_carrier == TailscalePeerCarrier::Direct)
            }) {
                let conn = conn.clone();
                return (s, conn);
            }
        }
    })
    .await
    .expect("initial live direct connection reports Tailscale peer Direct with DERP present");

    let initial_path_id = initial.1.primary.as_ref().unwrap().path_id.clone();
    let initial_kind = initial.1.primary.as_ref().unwrap().kind;
    assert!(
        initial_kind.is_direct(),
        "expected direct Shaman path, got {initial_kind:?}"
    );
    let m1 = initial
        .1
        .primary
        .as_ref()
        .unwrap()
        .tailscale_match
        .as_ref()
        .unwrap();
    assert_eq!(m1.attribution, TailscaleAttribution::AddressMatch);
    assert_eq!(m1.route_kind, TailscaleRouteKind::DirectPeer);
    assert_eq!(m1.peer_carrier, TailscalePeerCarrier::Direct);
    let initial_history_len = initial
        .0
        .remotes
        .iter()
        .find(|r| r.remote == "workstation")
        .map(|r| r.history.len())
        .unwrap_or(0);

    // 2. Transition Tailscale peer to DERP while Shaman stays direct.
    *provider.response.lock().unwrap() = Ok(r#"{
        "BackendState": "Running",
        "CurrentTailnet": {"Name": "corp-derp.ts.net"},
        "Self": {"ID": "self-derp", "PublicKey": "nodekey:selfderp", "TailscaleIPs": ["100.64.0.1"]},
        "Peer": {
            "nodekey:studio": {
                "ID": "peer-studio",
                "HostName": "secret-studio",
                "TailscaleIPs": ["127.0.0.1"],
                "Active": true,
                "Online": true,
                "CurAddr": "",
                "Relay": "sfo",
                "PeerRelay": ""
            }
        }
    }"#
    .to_owned());

    let after_derp = timeout(PROGRESS_DEADLINE, async {
        loop {
            let s = next_snapshot(&mut viewer).await;
            if let Some(conn) = s.connections.iter().find(|c| {
                c.remote_alias.as_deref() == Some("workstation")
                    && c.primary
                        .as_ref()
                        .and_then(|p| p.tailscale_match.as_ref())
                        .is_some_and(|m| m.peer_carrier == TailscalePeerCarrier::Derp)
            }) {
                let conn = conn.clone();
                return (s, conn);
            }
        }
    })
    .await
    .expect("Tailscale peer status transitions to DERP over SSE");

    // Shaman stays strictly Direct with the exact same path_id, zero backups, and zero new history transitions!
    let p2 = after_derp.1.primary.as_ref().unwrap();
    assert_eq!(p2.kind, initial_kind);
    assert_eq!(p2.path_id, initial_path_id);
    assert!(after_derp.1.backups.is_empty());
    let after_derp_history_len = after_derp
        .0
        .remotes
        .iter()
        .find(|r| r.remote == "workstation")
        .map(|r| r.history.len())
        .unwrap_or(0);
    assert_eq!(
        after_derp_history_len, initial_history_len,
        "Tailscale DERP transition must never create a false Shaman handoff, relay, or backup event in history"
    );

    // 3. Status refresh failure transitions Tailscale standing to Stale and clears
    //    derived Tailscale match while keeping the live Shaman connection valid.
    *provider.response.lock().unwrap() = Err(TailscaleStatusReadError::Failed);
    let after_failure = timeout(PROGRESS_DEADLINE, async {
        loop {
            let s = next_snapshot(&mut viewer).await;
            if s.tailscale_status == TailscaleStatusStanding::Stale {
                return s;
            }
        }
    })
    .await
    .expect("Tailscale status failure transitions standing to Stale");
    let surviving_conn = after_failure
        .connections
        .iter()
        .find(|c| c.remote_alias.as_deref() == Some("workstation"))
        .expect("live Shaman connection must remain valid through Tailscale status failure");
    assert_eq!(surviving_conn.primary.as_ref().unwrap().kind, initial_kind);
    assert!(
        surviving_conn
            .primary
            .as_ref()
            .unwrap()
            .tailscale_match
            .is_none(),
        "failed Tailscale status refresh must clear derived tailscale_match"
    );
}
