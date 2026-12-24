//! Integration tests for ADR-0123 / Issue #1188:
//! - Typed path events (generation fencing, route/interface/family changes,
//!   VPN loss while satisfied, expense/constraints/Low Data Mode, policy failures)
//! - Per-window visible session origin tracking (settled readers, remote
//!   subagents, listings alone are idle) and one coalesced recovery effort per remote
//! - Injectable active vs foreground-idle retry schedules, lost connectivity,
//!   and explicit retry bypassing backoff
//! - Overlays vs last background departure (flushing drafts, abandoning pending
//!   relay logins, stopping discovery/probes/retries while letting primary
//!   connections survive naturally, bounded background expiry)
//! - Genuine wake (evicting temporary LAN candidates even at the same address,
//!   re-checking permission, visible snapshot priority even after surviving
//!   `/health`, and relaunch draft preservation without persisting transcripts)

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use shaman::{
    protocol::Way,
    provider::{ProviderActivityId, ProviderEvent},
};
use shaman_pairing::{Keepalive, RedeemerTimings};
use shaman_thin_client::{
    AppSceneState, CoreTimings, DeviceLogin, ItemKind, LanDiscoveryPermission, NetworkInterface,
    NetworkInterfaceKind, NetworkPathUpdate, NetworkUnsatisfiedReason, PairingOutcome,
    RecoveryTimings, RemoteViewingMode, SessionFrame, TurnOutcome,
};

use crate::support::{self, Cut, Gate, Phone, SCRIPTED, ServingServer, WORKING, relay::TestRelay};

fn recovery_timings(recovery: RecoveryTimings) -> CoreTimings {
    let paced = support::timings();
    // Deliberately keep `paced.readers` (5 ms - 50 ms, even more aggressive
    // than production's 50 ms - 5 s default) so these tests prove independent
    // stream retry loops NEVER bypass background-probe suppression or
    // `RemoteRecovery`'s active/foreground-idle retry schedules!
    CoreTimings {
        redeemer: RedeemerTimings {
            handshake_timeout: Duration::from_millis(250),
            keepalive: Keepalive {
                interval: Duration::from_secs(120),
                timeout: Duration::from_secs(120),
            },
            ..paced.redeemer
        },
        check_deadline: Duration::from_millis(200),
        unreachable_after: Duration::from_millis(450),
        recovery,
        ..paced
    }
}

async fn pair_through(phone: &Phone, server: &ServingServer, gate: &Gate, name: &str) {
    let invite = server.invite(vec![Way::Direct(gate.address())]).await;
    let paired = phone
        .window
        .confirm_pairing(invite, name.to_owned(), "Pocket".to_owned())
        .await;
    assert_eq!(
        paired,
        PairingOutcome::Paired {
            name: name.to_owned()
        }
    );
}

fn workspace(holder: &tempfile::TempDir, name: &str) -> PathBuf {
    let path = holder.path().join(name);
    std::fs::create_dir_all(&path).expect("make Workspace");
    path
}

async fn listed_session(phone: &Phone, title: &str) -> String {
    let listing = phone
        .listing_until(|listing| {
            listing.active.iter().any(|row| row.title == title)
                || listing.settled.iter().any(|row| row.title == title)
        })
        .await;
    listing
        .active
        .into_iter()
        .map(|row| (row.title, row.session))
        .chain(
            listing
                .settled
                .into_iter()
                .map(|row| (row.title, row.session)),
        )
        .find(|(listed_title, _)| listed_title == title)
        .expect("listed session")
        .1
}

fn draft_on_disk(dir: &Path, key: &str) -> Option<String> {
    let bytes = std::fs::read(dir.join("drafts.json")).ok()?;
    let map: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(&bytes).ok()?;
    map.get(key)?.get("text")?.as_str().map(str::to_owned)
}

fn wifi_path(generation: u64, has_vpn: bool, is_constrained: bool) -> NetworkPathUpdate {
    NetworkPathUpdate {
        generation,
        has_path: true,
        interface_signature: if has_vpn {
            "en0:14:wifi|utun4:22:other".to_owned()
        } else {
            "en0:14:wifi".to_owned()
        },
        interfaces: vec![NetworkInterface {
            name: "en0".to_owned(),
            index: 14,
            kind: NetworkInterfaceKind::Wifi,
            is_vpn: false,
        }],
        gateways: vec!["192.168.1.1".to_owned()],
        supports_ipv4: true,
        supports_ipv6: true,
        has_vpn,
        is_expensive: false,
        is_constrained,
        unsatisfied_reason: NetworkUnsatisfiedReason::None,
    }
}

fn offline_path(generation: u64) -> NetworkPathUpdate {
    NetworkPathUpdate {
        generation,
        has_path: false,
        interface_signature: String::new(),
        interfaces: Vec::new(),
        gateways: Vec::new(),
        supports_ipv4: false,
        supports_ipv6: false,
        has_vpn: false,
        is_expensive: false,
        is_constrained: false,
        unsatisfied_reason: NetworkUnsatisfiedReason::NotAvailable,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn visible_session_origin_tracking_coalesced_recovery_and_retry_schedules() {
    let desk = ServingServer::start("thin-rec-desk").await;
    let lab = ServingServer::start("thin-rec-lab").await;
    let desk_gate = Gate::open(desk.serving_address()).await;
    let lab_gate = Gate::open(lab.serving_address()).await;

    let timings = recovery_timings(RecoveryTimings {
        promote_after: Duration::from_millis(80),
        reconnecting_after: Duration::from_millis(120),
        check_deadline: Duration::from_millis(200),
        active_retry_initial: Duration::from_millis(35),
        active_retry_max: Duration::from_millis(70),
        foreground_retry_initial: Duration::from_secs(5),
        foreground_retry_max: Duration::from_secs(10),
        retry_jitter_bps: Some(0),
    });
    let phone = Phone::with(timings);
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    phone.window.bind_scene("scene-1".to_owned());

    pair_through(&phone, &desk, &desk_gate, "desk").await;
    pair_through(&phone, &lab, &lab_gate, "lab").await;

    let holder = tempfile::tempdir().expect("temp workspaces");
    let desk_dir = workspace(&holder, WORKING);
    let lab_dir = workspace(&holder, WORKING);
    let desk_settled_dir = workspace(&holder, "settled");
    desk.begin(&desk_settled_dir, "Settled investigation").await;
    desk.begin(&desk_dir, "Active desk work").await;
    lab.begin(&lab_dir, "Remote subagent task").await;

    let settled_ref = listed_session(&phone, "Settled investigation").await;
    let active_desk_ref = listed_session(&phone, "Active desk work").await;
    let lab_ref = listed_session(&phone, "Remote subagent task").await;
    let desk_fp = settled_ref
        .split('/')
        .next()
        .expect("desk fingerprint")
        .to_owned();
    let lab_fp = lab_ref
        .split('/')
        .next()
        .expect("lab fingerprint")
        .to_owned();

    phone
        .core
        .settle(settled_ref.clone())
        .await
        .expect("settle session");
    phone.window.toggle_settled();
    phone
        .listing_until(|listing| {
            listing
                .settled
                .iter()
                .any(|row| row.title == "Settled investigation")
        })
        .await;

    // 1. Listings alone are idle (ForegroundIdle) for both remotes.
    assert_eq!(
        phone.core.viewing_mode(&desk_fp),
        RemoteViewingMode::ForegroundIdle
    );
    assert_eq!(
        phone.core.viewing_mode(&lab_fp),
        RemoteViewingMode::ForegroundIdle
    );

    // 2. Viewing a settled session counts as ActiveViewing for its origin!
    phone.window.set_visible_session(Some(settled_ref.clone()));
    assert_eq!(
        phone.core.viewing_mode(&desk_fp),
        RemoteViewingMode::ActiveViewing,
        "a foreground window showing even a settled session counts as active"
    );
    assert_eq!(
        phone.core.viewing_mode(&lab_fp),
        RemoteViewingMode::ForegroundIdle
    );

    // 3. Viewing a remote subagent on `lab` (even when pushed inside `desk`'s
    //    tree) tracks its ACTUAL session origin (`lab`), leaving `desk` idle.
    phone.window.set_visible_session(Some(lab_ref.clone()));
    assert_eq!(
        phone.core.viewing_mode(&lab_fp),
        RemoteViewingMode::ActiveViewing,
        "remote subagent counts for its actual origin"
    );
    assert_eq!(
        phone.core.viewing_mode(&desk_fp),
        RemoteViewingMode::ForegroundIdle
    );

    // 4. Two windows both viewing sessions on `desk` share one coalesced
    //    recovery effort, and `desk` (ActiveViewing, 35 ms retry) recovers
    //    promptly while `lab` (ForegroundIdle, 5 s retry) stays on idle backoff
    //    until explicit retry bypasses backoff!
    let window2 = phone.another_window();
    window2.window.bind_scene("scene-1".to_owned());
    phone.window.set_visible_session(Some(settled_ref.clone()));
    window2
        .window
        .set_visible_session(Some(active_desk_ref.clone()));
    assert_eq!(
        phone.core.viewing_mode(&desk_fp),
        RemoteViewingMode::ActiveViewing
    );
    assert_eq!(
        phone.core.viewing_mode(&lab_fp),
        RemoteViewingMode::ForegroundIdle
    );

    // Establish baseline path, then cut both gates and report a real route change
    // so both remotes fail their first recovery round and enter retry backoff.
    phone.core.network_path_updated(wifi_path(1, false, false));
    desk_gate.cut(Cut::Refusing);
    lab_gate.cut(Cut::Refusing);
    phone.core.network_path_updated(wifi_path(2, true, false));

    phone
        .listing_until(|listing| listing.unreachable.len() == 2)
        .await;
    // Allow both remotes' initial refusing recovery rounds to finish and enter
    // their respective active (35 ms) vs foreground-idle (5 s) backoff timers.
    tokio::time::sleep(Duration::from_millis(60)).await;

    desk_gate.mend();
    lab_gate.mend();
    phone
        .listing_until(|listing| !listing.unreachable.iter().any(|row| row.remote == desk_fp))
        .await;
    let listing_mid = phone.listing_until(|_| true).await;
    assert!(
        listing_mid
            .unreachable
            .iter()
            .any(|row| row.remote == lab_fp),
        "idle remote should still be on its longer foreground-idle schedule"
    );

    // Explicit retry bypasses `lab`'s 5 s idle backoff immediately.
    let started = tokio::time::Instant::now();
    phone
        .core
        .try_again(lab_fp.clone())
        .await
        .expect("explicit retry recovers lab immediately");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "explicit retry bypassed idle backoff"
    );
    phone
        .listing_until(|listing| listing.unreachable.is_empty())
        .await;

    drop(window2);
    phone.shutdown();
    desk.shutdown().await;
    lab.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn typed_path_changes_vpn_loss_policy_failure_and_low_data_mode() {
    let desk = ServingServer::start("thin-rec-vpn").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::with(recovery_timings(RecoveryTimings::default()));
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    phone.window.bind_scene("scene-1".to_owned());
    pair_through(&phone, &desk, &gate, "desk").await;

    let holder = tempfile::tempdir().expect("temp workspaces");
    let dir = workspace(&holder, WORKING);
    desk.begin(&dir, "Baseline task").await;
    let session_ref = listed_session(&phone, "Baseline task").await;
    phone.window.set_visible_session(Some(session_ref));

    // Establish baseline path at generation 5 with VPN active.
    phone.core.network_path_updated(wifi_path(5, true, false));
    tokio::time::sleep(Duration::from_millis(60)).await;
    let dialled_after_gen5 = gate.dialled();

    // 1. Stale generation (generation 4 < 5) must be ignored completely.
    gate.cut(Cut::Silent);
    gate.mend();
    phone.core.network_path_updated(wifi_path(4, false, false));
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        gate.dialled(),
        dialled_after_gen5,
        "stale network path generation must be ignored"
    );

    // 2. VPN loss while satisfied (`has_path: true`, `has_vpn: true -> false`,
    //    same Wi-Fi interface) MUST trigger recovery and replace the silent connection!
    desk.begin(&dir, "After VPN drop").await;
    phone.core.network_path_updated(wifi_path(6, false, false));
    phone
        .listing_until(|listing| {
            listing
                .active
                .iter()
                .any(|row| row.title == "After VPN drop")
        })
        .await;
    assert!(
        gate.dialled() > dialled_after_gen5,
        "VPN loss while satisfied must trigger recovery"
    );

    // 3. Low Data Mode (`is_constrained: true`) without route change sets the
    //    flag and suppresses standby eligibility without breaking a healthy link,
    //    while necessary recovery still works when the link later breaks.
    assert!(!phone.core.is_low_data_mode());
    phone.core.network_path_updated(wifi_path(7, false, true));
    assert!(phone.core.is_low_data_mode());
    assert!(!phone.core.is_standby_eligible("desk"));

    // Necessary recovery under Low Data Mode still succeeds on an IP family change.
    let dialled_before_family = gate.dialled();
    gate.cut(Cut::Silent);
    gate.mend();
    desk.begin(&dir, "After family change in Low Data Mode")
        .await;
    let mut ipv6_only = wifi_path(8, false, true);
    ipv6_only.supports_ipv4 = false;
    phone.core.network_path_updated(ipv6_only);
    phone
        .listing_until(|listing| {
            listing
                .active
                .iter()
                .any(|row| row.title == "After family change in Low Data Mode")
        })
        .await;
    assert!(
        gate.dialled() > dialled_before_family,
        "family change triggers necessary recovery even under Low Data Mode"
    );

    // 4. Policy failure (`LocalNetworkDenied`) marks LAN discovery permission Denied.
    phone.core.network_path_updated(NetworkPathUpdate {
        generation: 9,
        has_path: false,
        interface_signature: String::new(),
        interfaces: Vec::new(),
        gateways: Vec::new(),
        supports_ipv4: false,
        supports_ipv6: false,
        has_vpn: false,
        is_expensive: false,
        is_constrained: true,
        unsatisfied_reason: NetworkUnsatisfiedReason::LocalNetworkDenied,
    });
    assert_eq!(
        phone.core.lan_discovery_directive().permission,
        LanDiscoveryPermission::Denied
    );

    phone.shutdown();
    desk.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn overlays_last_background_departure_flushes_drafts_abandons_logins_and_suppresses_background_probes()
 {
    let relay = TestRelay::start().await;
    let desk = ServingServer::start("thin-rec-bg").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::with(recovery_timings(RecoveryTimings {
        active_retry_initial: Duration::from_millis(25),
        active_retry_max: Duration::from_millis(50),
        foreground_retry_initial: Duration::from_millis(40),
        foreground_retry_max: Duration::from_millis(80),
        retry_jitter_bps: Some(0),
        ..RecoveryTimings::default()
    }));

    // Two foreground scenes.
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    phone
        .core
        .report_scene_state("scene-2".to_owned(), AppSceneState::ForegroundActive);
    phone.window.bind_scene("scene-1".to_owned());

    desk.log_in_at(&relay, "octocat").await;
    desk.serve_through(&relay).await;
    let invite = desk
        .invite(vec![
            Way::Direct(gate.address()),
            Way::Relay(relay.address()),
        ])
        .await;
    assert_eq!(
        phone
            .window
            .confirm_pairing(invite, "desk".to_owned(), "Pocket".to_owned())
            .await,
        PairingOutcome::Paired {
            name: "desk".to_owned()
        }
    );
    let holder = tempfile::tempdir().expect("temp workspaces");
    let dir = workspace(&holder, WORKING);
    desk.begin(&dir, "Background lifecycle").await;
    let session_ref = listed_session(&phone, "Background lifecycle").await;
    phone.window.set_visible_session(Some(session_ref.clone()));

    // Start LAN discovery and a pending relay login.
    phone
        .core
        .report_lan_discovery_permission(LanDiscoveryPermission::Allowed);
    let initial_browse_gen = phone.core.lan_discovery_directive().browse_generation;
    assert!(phone.core.lan_discovery_directive().should_browse);

    let login = phone.log_in(&relay.address());
    let _code = login.code().await;

    // 1. System overlay on scene-1 (`ForegroundActive -> ForegroundInactive -> ForegroundActive`)
    //    must NOT count as background departure or genuine wake!
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundInactive);
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    assert_eq!(
        phone.core.lan_discovery_directive().browse_generation,
        initial_browse_gen,
        "overlay must not restart LAN discovery or bump browse generation"
    );
    assert!(
        phone.core.lan_discovery_directive().should_browse,
        "overlay keeps LAN discovery running"
    );
    assert!(
        matches!(
            login
                .until(|state| matches!(state, DeviceLogin::Waiting { .. }))
                .await,
            DeviceLogin::Waiting { .. }
        ),
        "overlay must not abandon pending relay login"
    );

    // 2. First scene backgrounds while scene-2 stays ForegroundActive: still foreground!
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::Background);
    assert!(phone.core.lan_discovery_directive().should_browse);

    // Edit a draft right before the LAST scene backgrounds (within the debounce window).
    let reading = phone.open(&session_ref);
    reading
        .frame_until(|frame| frame.title == "Background lifecycle")
        .await;
    phone.window.set_draft(
        session_ref.clone(),
        "unsaved draft before background".to_owned(),
        0,
    );

    // 3. Last scene backgrounds:
    //    - Flushes drafts immediately
    //    - Abandons pending relay login
    //    - Stops LAN discovery
    //    - Leaves primary connection intact (no forced disconnect)
    //    - Zero background probes/retries even on path changes or cut gates!
    let dialled_before_bg = gate.dialled();
    phone
        .core
        .report_scene_state("scene-2".to_owned(), AppSceneState::Background);

    assert_eq!(
        draft_on_disk(phone.directory(), &session_ref).as_deref(),
        Some("unsaved draft before background"),
        "last background departure flushes drafts immediately"
    );
    assert!(
        !phone.core.lan_discovery_directive().should_browse,
        "last background departure stops LAN discovery"
    );
    login
        .until(|state| matches!(state, DeviceLogin::Failed { .. }))
        .await;
    let desk_fp = session_ref
        .split('/')
        .next()
        .expect("desk fingerprint")
        .to_owned();
    assert_eq!(
        phone.core.viewing_mode(&desk_fp),
        RemoteViewingMode::Background
    );

    // Primary connection survives naturally in background.
    desk.begin(&dir, "Delivered over surviving connection")
        .await;
    phone
        .listing_until(|listing| {
            listing
                .active
                .iter()
                .any(|row| row.title == "Delivered over surviving connection")
        })
        .await;
    assert_eq!(
        gate.dialled(),
        dialled_before_bg,
        "primary connection survived naturally without redial"
    );

    // Cut gate and fire network path changes while backgrounded: ZERO probes or retries!
    gate.cut(Cut::Refusing);
    let attempted_before = gate.attempted();
    phone.core.network_path_updated(wifi_path(10, false, false));
    phone.core.network_path_updated(wifi_path(11, true, false));
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert_eq!(
        gate.attempted(),
        attempted_before,
        "no background probes or retries while app is backgrounded"
    );

    // Bounded background expiration flushes any draft synchronously.
    phone.window.set_draft(
        session_ref.clone(),
        "flushed on background time expiry".to_owned(),
        0,
    );
    phone.core.background_time_expired();
    assert_eq!(
        draft_on_disk(phone.directory(), &session_ref).as_deref(),
        Some("flushed on background time expiry"),
        "background_time_expired flushes drafts synchronously"
    );

    drop(reading);
    phone.shutdown();
    desk.shutdown().await;
    drop(relay);
}

#[tokio::test(flavor = "multi_thread")]
async fn genuine_wake_evicts_same_address_candidates_rechecks_permission_prioritizes_visible_snapshots_and_preserves_drafts_on_relaunch()
 {
    let desk = ServingServer::start("thin-rec-wake").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::with(recovery_timings(RecoveryTimings {
        reconnecting_after: Duration::from_millis(80),
        ..RecoveryTimings::default()
    }));
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    phone.window.bind_scene("scene-1".to_owned());
    pair_through(&phone, &desk, &gate, "desk").await;

    let holder = tempfile::tempdir().expect("temp workspaces");
    let scripted_dir = workspace(&holder, SCRIPTED);
    let session_id = desk.begin(&scripted_dir, "Wake snapshot check").await;
    let script = desk.script().await;
    script
        .send(Ok(ProviderEvent::CommandStarted {
            read: None,
            activity_id: ProviderActivityId::new("test"),
            command: "cargo test".to_owned(),
            cwd: None,
        }
        .into()))
        .expect("script receives command");

    let session_ref = listed_session(&phone, "Wake snapshot check").await;
    phone.window.set_visible_session(Some(session_ref.clone()));
    let reading = phone.open(&session_ref);
    reading
        .conversation_until(|items| {
            items.iter().any(
                |item| matches!(&item.kind, ItemKind::Turn { card } if card.line == "cargo test"),
            )
        })
        .await;

    // Mark LAN permission Denied before going to background.
    phone
        .core
        .report_lan_discovery_permission(LanDiscoveryPermission::Denied);
    assert_eq!(
        phone.core.lan_discovery_directive().permission,
        LanDiscoveryPermission::Denied
    );
    let browse_gen_before = phone.core.lan_discovery_directive().browse_generation;

    // Background the last scene.
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::Background);

    // While backgrounded, interrupt the session on the server while keeping the
    // TCP/H2 connection healthy (so `/health` will PASS on wake — ADR-0123 still
    // requires refreshing visible sessions from authoritative snapshots!).
    desk.interrupt(session_id).await;

    // Genuine return to foreground:
    // 1. Permission resets `Denied -> Unknown` for fresh check and browse restarts
    //    when allowed again (same-address temporary candidates discarded on wake).
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    assert_eq!(
        phone.core.lan_discovery_directive().permission,
        LanDiscoveryPermission::Unknown,
        "genuine wake resets Denied permission to Unknown for re-check"
    );
    phone
        .core
        .report_lan_discovery_permission(LanDiscoveryPermission::Allowed);
    assert!(
        phone.core.lan_discovery_directive().browse_generation > browse_gen_before,
        "genuine wake bumps browse generation to discard stale temporary candidates"
    );

    // 2. Visible session refreshes from authoritative snapshot even though the
    //    surviving connection stayed healthy!
    reading
        .conversation_until(|items| {
            items.iter().any(|item| {
                matches!(
                    &item.kind,
                    ItemKind::Turn { card } if card.outcome == TurnOutcome::Stopped
                )
            })
        })
        .await;

    // 3. Cut the server so the session becomes unreachable:
    //    - composer stays visible with `can_send == false` and `unreachable` message
    //    - user can still edit a draft
    //    - draft is preserved across termination & relaunch without persisting transcripts.
    gate.cut(Cut::Refusing);
    phone.core.network_path_updated(wifi_path(20, false, false));
    let stale_frame: SessionFrame = reading
        .frame_until(|frame| {
            frame
                .composer
                .as_ref()
                .is_some_and(|c| !c.can_send && c.unreachable.is_some())
        })
        .await;
    let composer = stale_frame.composer.expect("composer visible while stale");
    assert!(!composer.can_send, "stale sends disabled");
    assert_eq!(
        stale_frame.bar.and_then(|b| b.stop),
        None,
        "Stop disabled while stale"
    );

    phone.window.set_draft(
        session_ref.clone(),
        "draft written while offline".to_owned(),
        0,
    );
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::Background);

    // Simulate process termination and relaunch with the same state directory.
    drop(reading);
    gate.mend();
    let relaunched = phone.relaunched_after(|state_dir| {
        assert_eq!(
            draft_on_disk(state_dir, &session_ref).as_deref(),
            Some("draft written while offline")
        );
        for entry in std::fs::read_dir(state_dir).expect("read state dir") {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(
                !name.contains("transcript"),
                "transcripts must never be persisted: found {name}"
            );
        }
    });
    relaunched
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    relaunched.window.bind_scene("scene-1".to_owned());
    let reopened = relaunched.open(&session_ref);
    reopened
        .frame_until(|frame| frame.title == "Wake snapshot check")
        .await;
    let restored_draft = relaunched.window.draft(session_ref.clone());
    assert_eq!(restored_draft.text, "draft written while offline");

    // Sending now that connection is healthy works cleanly without offline queue replay.
    reopened
        .session
        .send("draft written while offline".to_owned())
        .await
        .expect("explicit send after relaunch succeeds");

    drop(reopened);
    relaunched.shutdown();
    desk.shutdown().await;
}

/// Regression test for ADR-0123 / #1188 Spec findings:
/// 1. On genuine return when the surviving connection passes `/health`
///    (`Survived`), visible sessions refresh from authoritative snapshots AND
///    listings reconcile cleanly without needing a new TCP dial.
/// 2. When a `GenuineWake` recovery round is superseded mid-flight by a
///    concurrent newer-generation `PathOrSuspect`, sticky `wake_refresh_pending`
///    is preserved so the succeeding round still refreshes visible snapshots
///    and reconciles listings!
#[tokio::test(flavor = "multi_thread")]
async fn genuine_wake_reconciles_listings_after_surviving_health_and_preserves_wake_refresh_across_superseded_path_change()
 {
    let desk = ServingServer::start("thin-rec-wake-supersede").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::with(recovery_timings(RecoveryTimings {
        promote_after: Duration::from_millis(80),
        reconnecting_after: Duration::from_millis(120),
        check_deadline: Duration::from_millis(250),
        ..RecoveryTimings::default()
    }));
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    phone.window.bind_scene("scene-1".to_owned());
    pair_through(&phone, &desk, &gate, "desk").await;

    let holder = tempfile::tempdir().expect("temp workspaces");
    let scripted_dir = workspace(&holder, SCRIPTED);
    let session_id = desk.begin(&scripted_dir, "Superseded wake check").await;
    let script = desk.script().await;
    script
        .send(Ok(ProviderEvent::CommandStarted {
            read: None,
            activity_id: ProviderActivityId::new("lint"),
            command: "cargo clippy".to_owned(),
            cwd: None,
        }
        .into()))
        .expect("script receives command");

    let session_ref = listed_session(&phone, "Superseded wake check").await;
    phone.window.set_visible_session(Some(session_ref.clone()));
    let reading = phone.open(&session_ref);
    reading
        .conversation_until(|items| {
            items.iter().any(
                |item| matches!(&item.kind, ItemKind::Turn { card } if card.line == "cargo clippy"),
            )
        })
        .await;

    // Establish baseline path at generation 1.
    phone.core.network_path_updated(wifi_path(1, false, false));

    // Part 1: Genuine return when the surviving connection passes `/health`
    // (`Survived` while preparing an alternative in parallel per ADR-0123)
    // still reconciles listings and refreshes visible snapshots promptly.
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::Background);
    desk.begin(&workspace(&holder, WORKING), "Listed on surviving wake")
        .await;
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    phone
        .listing_until(|listing| {
            listing
                .active
                .iter()
                .any(|row| row.title == "Listed on surviving wake")
        })
        .await;

    // Part 2: Background the app, then hold the old connection silent so
    // `GenuineWake` enters validation and can be superseded mid-flight by a
    // newer-generation `network_path_updated` (`PathOrSuspect`)!
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::Background);
    gate.cut(Cut::Silent);
    desk.interrupt(session_id).await;
    desk.begin(&workspace(&holder, WORKING), "Created while asleep")
        .await;

    // Genuine return starts `GenuineWake` round (which stalls on the silent gate).
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Mend the gate and immediately supersede the in-flight `GenuineWake` round
    // with a newer-generation `PathOrSuspect` (VPN toggled while satisfied).
    gate.mend();
    phone.core.network_path_updated(wifi_path(2, true, false));

    // Sticky `wake_refresh_pending` MUST survive supersession so BOTH the
    // visible session refreshes its snapshot AND listings reconcile!
    reading
        .conversation_until(|items| {
            items.iter().any(|item| {
                matches!(
                    &item.kind,
                    ItemKind::Turn { card } if card.outcome == TurnOutcome::Stopped
                )
            })
        })
        .await;
    phone
        .listing_until(|listing| {
            listing
                .active
                .iter()
                .any(|row| row.title == "Created while asleep")
        })
        .await;

    drop(reading);
    phone.shutdown();
    desk.shutdown().await;
}

/// Phase 2 (#1190): Real direct HTTP/3 phone lifecycle end-to-end — pairs
/// straight over the server's default dual-port invite, verifies actual
/// `Direct · QUIC` carrying path in both `ServerRow::connection` and server
/// `Peer::active_paths`, runs explicit `check_connectivity`, verifies
/// background -> network change -> wake expires check age and refreshes visible
/// session snapshots over direct HTTP/3, and verifies bounded redacted history
/// is anonymous and cleared on removal.
#[tokio::test]
async fn direct_http3_phone_lifecycle_tracks_active_path_check_age_expiry_and_redacted_history() {
    let desk = ServingServer::start("h3-phone-lifecycle").await;
    let phone = Phone::with(recovery_timings(RecoveryTimings {
        active_retry_initial: Duration::from_millis(20),
        active_retry_max: Duration::from_millis(80),
        foreground_retry_initial: Duration::from_millis(50),
        foreground_retry_max: Duration::from_millis(120),
        reconnecting_after: Duration::from_millis(40),
        check_deadline: Duration::from_millis(200),
        ..RecoveryTimings::default()
    }));
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    phone.window.bind_scene("scene-1".to_owned());

    // Pair directly using the server's default Phase 2 dual-port invite (no relay,
    // no TCP gate — straight over real direct HTTP/3!).
    let invite = desk.invite_as_issued().await;
    let paired = phone
        .window
        .confirm_pairing(invite, "desk".to_owned(), "Pocket".to_owned())
        .await;
    assert_eq!(
        paired,
        PairingOutcome::Paired {
            name: "desk".to_owned()
        }
    );

    let holder = tempfile::tempdir().expect("temp workspaces");
    let dir = workspace(&holder, WORKING);
    let _session_id = desk.begin(&dir, "Hello over direct HTTP/3").await;
    let session_ref = listed_session(&phone, "Hello over direct HTTP/3").await;
    phone.window.set_visible_session(Some(session_ref.clone()));
    let reading = phone.open(&session_ref);
    reading.conversation_until(|items| !items.is_empty()).await;

    // Verify real direct HTTP/3 is carrying selected work on BOTH sides!
    let servers = phone
        .servers_until(|s| {
            s.remotes.iter().any(|r| {
                r.name == "desk"
                    && r.connection.selected_work_path.as_deref() == Some("Direct · QUIC")
            })
        })
        .await;
    let desk_row = servers
        .remotes
        .iter()
        .find(|r| r.name == "desk")
        .expect("desk row present");
    assert_eq!(
        desk_row.connection.selected_work_path.as_deref(),
        Some("Direct · QUIC")
    );
    assert!(
        desk_row.connection.validated_backup.is_none(),
        "must not claim a validated backup when none is validated"
    );
    assert!(
        desk_row.connection.last_check_age.is_none(),
        "passive view must not fabricate a check age before Check connectivity"
    );
    let peers = desk.peers().await;
    assert!(
        peers.iter().any(|p| p
            .active_paths
            .iter()
            .any(|ap| ap.kind == shaman::protocol::ServingPathKind::DirectQuic)),
        "serving server must report DirectQuic in Peer::active_paths: {peers:?}"
    );

    // Run explicit bounded Check connectivity -> stamps check age and history.
    phone
        .core
        .check_connectivity(desk_row.remote.clone())
        .await
        .expect("check connectivity succeeds");
    let checked_servers = phone
        .servers_until(|s| {
            s.remotes
                .iter()
                .any(|r| r.name == "desk" && r.connection.last_check_age.is_some())
        })
        .await;
    let checked_row = checked_servers
        .remotes
        .iter()
        .find(|r| r.name == "desk")
        .expect("checked desk row");
    assert!(
        !checked_row
            .connection
            .redacted_history_copy
            .contains("desk"),
        "redacted copy must exclude remote name: {}",
        checked_row.connection.redacted_history_copy
    );
    assert!(
        !checked_row
            .connection
            .redacted_history_copy
            .contains(&desk.fingerprint()),
        "redacted copy must exclude fingerprint: {}",
        checked_row.connection.redacted_history_copy
    );

    // Background -> create new session while asleep -> network path change + wake:
    // expires stale check age and refreshes visible session/listing over direct HTTP/3!
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::Background);
    desk.begin(&dir, "Created while phone slept over H3").await;
    phone.core.network_path_updated(wifi_path(2, false, false));
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);

    phone
        .listing_until(|listing| {
            listing
                .active
                .iter()
                .any(|row| row.title == "Created while phone slept over H3")
        })
        .await;
    let after_wake = phone
        .servers_until(|s| {
            s.remotes
                .iter()
                .any(|r| r.name == "desk" && r.connection.last_check_age.is_none())
        })
        .await;
    assert!(
        after_wake
            .remotes
            .iter()
            .find(|r| r.name == "desk")
            .unwrap()
            .connection
            .last_check_age
            .is_none(),
        "network change + wake must expire cached check age"
    );

    drop(reading);
    phone.shutdown();
    desk.shutdown().await;
}

/// Phase 2 (#1190): End-to-end no-survivor active-session snapshot recovery
/// over actual direct HTTP/3. Holds a live open session SSE subscription on the
/// thin client over direct HTTP/3, cuts the route with zero surviving paths by
/// restarting the serving server on its fixed dual-port address, mutates the
/// open session while disconnected, and verifies single-publisher fencing plus
/// authoritative snapshot recovery via `reading.conversation_until(...)` over a
/// fresh direct HTTP/3 connection.
#[tokio::test(flavor = "multi_thread")]
async fn direct_http3_no_survivor_cut_fences_old_stream_and_recovers_session_snapshot() {
    let desk = ServingServer::start("h3-no-survivor-session").await;
    let phone = Phone::with(recovery_timings(RecoveryTimings {
        active_retry_initial: Duration::from_millis(20),
        active_retry_max: Duration::from_millis(80),
        foreground_retry_initial: Duration::from_millis(50),
        foreground_retry_max: Duration::from_millis(120),
        reconnecting_after: Duration::from_millis(40),
        check_deadline: Duration::from_millis(200),
        ..RecoveryTimings::default()
    }));
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    phone.window.bind_scene("scene-1".to_owned());

    let invite = desk.invite_as_issued().await;
    let paired = phone
        .window
        .confirm_pairing(invite, "desk".to_owned(), "Pocket".to_owned())
        .await;
    assert_eq!(
        paired,
        PairingOutcome::Paired {
            name: "desk".to_owned()
        }
    );

    let holder = tempfile::tempdir().expect("temp workspaces");
    let dir = workspace(&holder, SCRIPTED);
    let session_id = desk.begin(&dir, "Before H3 route cut").await;
    let script = desk.script().await;
    script
        .send(Ok(ProviderEvent::CommandStarted {
            read: None,
            activity_id: ProviderActivityId::new("before-cut"),
            command: "cargo check --before-cut".to_owned(),
            cwd: None,
        }
        .into()))
        .expect("script receives pre-cut command");
    let session_ref = listed_session(&phone, "Before H3 route cut").await;
    phone.window.set_visible_session(Some(session_ref.clone()));
    let reading = phone.open(&session_ref);
    reading
        .conversation_until(|items| {
            items.iter().any(|item| {
                matches!(&item.kind, ItemKind::Turn { card } if card.line == "cargo check --before-cut")
            })
        })
        .await;

    // Confirm real direct HTTP/3 is carrying selected work before the cut.
    let before_cut = phone
        .servers_until(|s| {
            s.remotes.iter().any(|r| {
                r.name == "desk"
                    && r.connection.selected_work_path.as_deref() == Some("Direct · QUIC")
            })
        })
        .await;
    let before_row = before_cut
        .remotes
        .iter()
        .find(|r| r.name == "desk")
        .expect("desk row before cut");
    assert_eq!(
        before_row.connection.active_connections,
        vec!["Direct · QUIC · carrying selected work".to_owned()]
    );
    assert!(!before_row.connection.has_overlapping_connections);

    // No-survivor cut: drop network path + close the serving TCP+UDP listener
    // completely (killing every live direct HTTP/3 connection and SSE stream
    // with zero survivors), mutate the open session locally while disconnected,
    // reopen the dual-port listener on the exact same TCP+UDP port, and bring
    // the phone back online on a fresh Wi-Fi generation so recovery dials a
    // brand-new direct HTTP/3 connection and fetches an authoritative snapshot.
    phone.core.network_path_updated(offline_path(2));
    desk.set_serving_listener(false).await;
    desk.interrupt(session_id).await;
    desk.admit_prompt(session_id, "After H3 no-survivor snapshot recovery")
        .await;
    let server_snapshot = desk.read(session_id).await;
    assert!(
        server_snapshot
            .messages
            .iter()
            .any(|m| m.content == "After H3 no-survivor snapshot recovery"),
        "server snapshot during cut must contain new prompt; messages={:?}",
        server_snapshot.messages
    );
    desk.set_serving_listener(true).await;
    phone.core.network_path_updated(wifi_path(3, false, false));

    let recovered_items = reading
        .conversation_until(|items| {
            items.iter().any(|item| {
                matches!(
                    &item.kind,
                    ItemKind::UserMessage { text, .. }
                        if text == "After H3 no-survivor snapshot recovery"
                )
            })
        })
        .await;
    let recovered_matches = recovered_items
        .items
        .iter()
        .filter(|item| {
            matches!(
                &item.kind,
                ItemKind::UserMessage { text, .. }
                    if text == "After H3 no-survivor snapshot recovery"
            )
        })
        .count();
    assert_eq!(
        recovered_matches, 1,
        "single-publisher fencing must prevent duplicate transcript items on snapshot recovery"
    );

    // Confirm the recovered session stream is once again riding actual Direct · QUIC.
    let after_cut = phone
        .servers_until(|s| {
            s.remotes.iter().any(|r| {
                r.name == "desk"
                    && r.connection.selected_work_path.as_deref() == Some("Direct · QUIC")
            })
        })
        .await;
    let after_row = after_cut
        .remotes
        .iter()
        .find(|r| r.name == "desk")
        .expect("desk row after cut");
    assert_eq!(
        after_row.connection.selected_work_path.as_deref(),
        Some("Direct · QUIC")
    );
    assert!(
        after_row
            .connection
            .redacted_history_copy
            .starts_with("Shaman connectivity history (redacted)\n"),
        "live redacted history copy uses canonical header: {}",
        after_row.connection.redacted_history_copy
    );

    drop(reading);
    phone.shutdown();
    desk.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn initial_path_during_cold_start_does_not_compete_with_listing() {
    let desk = ServingServer::start("thin-initial-path").await;
    let gate = Gate::open(desk.serving_address()).await;
    let mut timings = recovery_timings(RecoveryTimings::default());
    timings.redeemer.handshake_timeout = Duration::from_millis(800);
    timings.check_deadline = Duration::from_millis(100);
    let phone = Phone::with(timings);
    pair_through(&phone, &desk, &gate, "desk").await;
    phone
        .listing_until(|listing| listing.waiting.is_none())
        .await;
    let mut before = 0;
    let phone = phone.relaunched_after(|_| {
        gate.cut(Cut::Silent);
        before = gate.attempted();
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while gate.attempted() == before {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("cold listing began a dial");
    phone.core.network_path_updated(wifi_path(1, false, false));
    phone
        .core
        .report_scene_state("main".into(), AppSceneState::ForegroundActive);
    phone
        .core
        .report_lan_discovery_permission(LanDiscoveryPermission::Allowed);
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert_eq!(
        gate.attempted() - before,
        1,
        "the baseline path must not start a competing recovery dial"
    );
    phone.shutdown();
    desk.shutdown().await;
}
