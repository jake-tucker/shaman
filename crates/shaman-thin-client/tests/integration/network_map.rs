//! Phone-centred network map observations through real Serving Servers and the
//! `ThinClient` boundary (Spec #1276 Phase 4, #1251, #1301):
//! - passive opening starts no probes, dials, permission prompts, or active
//!   viewing demand (`RemoteViewingMode` stays `ForegroundIdle`), and never
//!   moves any window's landing or changes an open session;
//! - paired servers appear with full identity fingerprint, offered ways,
//!   access standing, and live/idle observations;
//! - multiple watchers share one passive device-wide observation stream;
//! - wake / genuine foreground return immediately marks observations stale
//!   (`Refreshing`) with no ready backup confirmed, then returns to `Fresh`;
//! - removing a paired server removes it cleanly from the map snapshot.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use shaman::protocol::{PeerGrant, PostureCeiling, Way};
use shaman_thin_client::{
    AppSceneState, LanDiscoveryPermission, NetworkInterface, NetworkInterfaceKind,
    NetworkMapDiscoveryStanding, NetworkMapFreshness, NetworkMapListener,
    NetworkMapRemoteDetailStatus, NetworkMapReporterCoverageState, NetworkMapSnapshot,
    NetworkPathUpdate, NetworkUnsatisfiedReason, PairingOutcome, RemoteViewingMode,
};
use tokio::sync::watch;

use crate::support::{Gate, Phone, ServingServer};

struct SnapshotCollector {
    tx: watch::Sender<Option<NetworkMapSnapshot>>,
    history: Mutex<Vec<NetworkMapSnapshot>>,
}

impl SnapshotCollector {
    fn new() -> (Arc<Self>, watch::Receiver<Option<NetworkMapSnapshot>>) {
        let (tx, rx) = watch::channel(None);
        (
            Arc::new(Self {
                tx,
                history: Mutex::new(Vec::new()),
            }),
            rx,
        )
    }

    fn history(&self) -> Vec<NetworkMapSnapshot> {
        self.history.lock().unwrap().clone()
    }
}

impl NetworkMapListener for SnapshotCollector {
    fn changed(&self, snapshot: NetworkMapSnapshot) {
        self.history.lock().unwrap().push(snapshot.clone());
        let _ = self.tx.send(Some(snapshot));
    }
}

async fn wait_for_history(
    label: &str,
    collector: &SnapshotCollector,
    rx: &mut watch::Receiver<Option<NetworkMapSnapshot>>,
    predicate: impl Fn(&NetworkMapSnapshot) -> bool,
) -> NetworkMapSnapshot {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(found) = collector.history().into_iter().rev().find(&predicate) {
                return found;
            }
            rx.changed().await.expect("network map stream stayed open");
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for {label}; history={:?}",
            collector
                .history()
                .iter()
                .map(|s| (s.revision, s.freshness, s.servers.len()))
                .collect::<Vec<_>>()
        )
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn watching_network_map_is_passive_and_follows_pairings_wake_and_removal() {
    let server = ServingServer::start("thin-netmap-studio").await;
    let phone = Phone::new();

    // 1. Unpaired phone starts fresh with zero paired servers and zero
    //    viewing demand.
    let (collector_a, mut rx_a) = SnapshotCollector::new();
    let _sub_a = phone.core.watch_network_map(collector_a.clone());

    let initial =
        wait_for_history("initial", &collector_a, &mut rx_a, |s| s.servers.is_empty()).await;
    assert_eq!(initial.freshness, NetworkMapFreshness::Fresh);
    assert_eq!(initial.freshness_banner, None);
    assert_eq!(initial.phone.name, "This iPhone");
    assert_eq!(initial.phone.node_detail, "No paired servers");

    // 2. Pair with a real server; watching the map adds no active viewing
    //    demand and never moves the window's landing or opens a session.
    let invite = server
        .invite(vec![Way::Direct(server.serving_address())])
        .await;
    let outcome = phone
        .window
        .confirm_pairing_reviewed(invite, "Studio".to_owned(), "Pocket".to_owned(), true)
        .await;
    assert_eq!(
        outcome,
        PairingOutcome::Paired {
            name: "Studio".to_owned()
        }
    );

    let paired = wait_for_history("paired", &collector_a, &mut rx_a, |s| {
        s.servers.iter().any(|srv| srv.name == "Studio")
    })
    .await;
    let studio = paired
        .servers
        .iter()
        .find(|srv| srv.name == "Studio")
        .expect("Studio present");
    assert!(!studio.id.is_empty());
    assert_eq!(studio.direction_label, "This iPhone → Studio");
    // Default snapshot shows only non-identifying way categories, never raw IP/port.
    assert_eq!(studio.offered_ways_summary, "1 direct address");
    let serving_addr = server.serving_address().to_string();
    assert!(!studio.offered_ways_summary.contains(&serving_addr));
    assert!(studio.can_check_connectivity);
    assert!(studio.has_sensitive_details);

    // On-demand sensitive details reveal the permitted direct address.
    let details = phone
        .core
        .network_map_sensitive_details(studio.id.clone())
        .expect("sensitive details for Studio");
    assert!(
        details
            .offered_ways
            .iter()
            .any(|w| w.contains(&serving_addr))
    );

    // Redacted diagnostics exclude raw IP, machine alias, and fingerprint even after reveal.
    let diag = phone
        .core
        .network_map_redacted_diagnostics(studio.id.clone(), None);
    assert!(diag.contains("Shaman network diagnostics (redacted)"));
    assert!(diag.contains("1 direct address"));
    assert!(!diag.contains(&serving_addr));
    assert!(!diag.contains("Studio"));
    assert!(!diag.contains(&studio.id));

    // Confirmed local-network denial shows a Settings banner, withdraws discovery
    // groups, and retains independently known paired servers.
    let _ = phone
        .core
        .report_lan_discovery_permission(LanDiscoveryPermission::Denied);
    let denied = wait_for_history("local network denied", &collector_a, &mut rx_a, |s| {
        s.discovery_standing == NetworkMapDiscoveryStanding::Denied
    })
    .await;
    assert!(denied.discovery_groups.is_empty());
    let banner = denied
        .discovery_banner
        .as_ref()
        .expect("denial banner present");
    assert_eq!(banner.title, "Local network access denied");
    assert_eq!(banner.settings_label, "Open Settings");
    assert!(denied.servers.iter().any(|srv| srv.name == "Studio"));
    let _ = phone
        .core
        .report_lan_discovery_permission(LanDiscoveryPermission::Allowed);

    // Bring a scene foreground without opening any session: watching the
    // network map must NEVER count as ActiveViewing.
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    assert_eq!(
        phone.core.viewing_mode(&studio.id),
        RemoteViewingMode::ForegroundIdle,
        "opening the network map must not add active viewing demand"
    );

    // 3. A second watcher (simulating a second window) shares the same passive
    //    observation stream immediately.
    let (collector_b, mut rx_b) = SnapshotCollector::new();
    let _sub_b = phone.core.watch_network_map(collector_b.clone());
    let shared = wait_for_history("shared", &collector_b, &mut rx_b, |s| {
        s.servers.iter().any(|srv| srv.name == "Studio")
    })
    .await;
    assert_eq!(shared.servers.len(), 1);

    // 4. Genuine wake WHILE the phone is online (`has_path == true`) immediately
    //    marks observations stale (`Refreshing`) and holds `Refreshing` across
    //    listing re-renders with zero ready backups until genuine fresh post-wake
    //    connectivity evidence arrives (e.g. an explicit check or transport event).
    phone.core.network_path_updated(NetworkPathUpdate {
        generation: 1,
        has_path: true,
        interface_signature: "en0".to_owned(),
        interfaces: Vec::new(),
        gateways: Vec::new(),
        supports_ipv4: true,
        supports_ipv6: true,
        has_vpn: false,
        is_expensive: false,
        is_constrained: false,
        unsatisfied_reason: NetworkUnsatisfiedReason::None,
    });
    let _ = phone.core.note_system_wake();
    let stale = wait_for_history("stale while online", &collector_a, &mut rx_a, |s| {
        s.freshness == NetworkMapFreshness::Refreshing
    })
    .await;
    assert!(stale.freshness_banner.is_some());
    for srv in &stale.servers {
        for conn in &srv.connections {
            assert!(
                !conn.has_ready_backup,
                "stale snapshot must never mark a backup ready"
            );
        }
    }

    // Trigger genuine post-wake connectivity observation (explicit check) and
    // verify the map returns to `Fresh`.
    phone
        .core
        .check_connectivity(studio.id.clone())
        .await
        .expect("check connectivity succeeded");
    let recovered = wait_for_history("fresh after wake", &collector_a, &mut rx_a, |s| {
        s.revision > stale.revision
            && s.freshness == NetworkMapFreshness::Fresh
            && s.servers
                .iter()
                .any(|srv| srv.name == "Studio" && srv.check_standing_label.contains("Reachable"))
    })
    .await;
    assert_eq!(recovered.freshness_banner, None);
    let recovered_studio = recovered
        .servers
        .iter()
        .find(|srv| srv.name == "Studio")
        .expect("Studio present after check");
    assert!(
        recovered_studio
            .check_standing_label
            .contains("does not establish a live path"),
        "expected explicit check disclaimer, got: {}",
        recovered_studio.check_standing_label
    );

    // Revisions strictly increase across updates.
    let revs: Vec<u64> = collector_a.history().iter().map(|s| s.revision).collect();
    assert!(revs.windows(2).all(|pair| pair[0] <= pair[1]));

    // 5. Removing the paired server removes it cleanly from the map.
    phone
        .core
        .remove_remote(studio.id.clone())
        .await
        .expect("remove remote succeeded");
    let removed = wait_for_history("removed", &collector_a, &mut rx_a, |s| {
        s.revision > stale.revision && s.servers.is_empty()
    })
    .await;
    assert_eq!(removed.phone.node_detail, "No paired servers");
}

#[tokio::test(flavor = "multi_thread")]
async fn authorised_remote_network_shares_one_subscription_and_clears_on_last_departure_or_background()
 {
    let studio = ServingServer::start("thin-netmap-remote-studio").await;
    let nas = ServingServer::start("thin-netmap-remote-nas").await;
    let phone = Phone::new();

    // Pair Studio -> NAS and enable mutual network sharing between them so
    // Studio discloses NAS as a report-only machine to Phone (which never
    // pairs with NAS).
    studio.pair_with(&nas, "NAS").await;
    let nas_peers = nas.peers().await;
    let studio_fp_on_nas = nas_peers
        .first()
        .expect("Studio paired on NAS")
        .fingerprint
        .clone();
    studio.set_remote_network_sharing("NAS", true).await;
    nas.set_peer_network_sharing(&studio_fp_on_nas, true).await;
    studio.probe_remote("NAS").await;

    // Pair Phone ONLY with Studio so an existing authenticated outgoing
    // connection opens, and enable mutual sharing on Phone <-> Studio too so
    // Studio discloses the live authenticated connection with a real detail_ref.
    let invite = studio
        .invite_reviewed(vec![Way::Direct(studio.serving_address())])
        .await;
    let _ = phone.window.prepare_pairing(invite.clone()).await;
    let outcome = phone
        .window
        .confirm_pairing_reviewed(invite, "Studio".to_owned(), "Pocket".to_owned(), true)
        .await;
    assert_eq!(
        outcome,
        PairingOutcome::Paired {
            name: "Studio".to_owned()
        }
    );
    let phone_fp = phone.device().await.fingerprint;
    let studio_remote_id = phone.servers().await.remotes[0].remote.clone();
    phone
        .core
        .set_network_sharing(studio_remote_id, true)
        .await
        .expect("phone enables sharing with Studio");
    studio.set_peer_network_sharing(&phone_fp, true).await;

    // Report scene foreground active.
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);

    // Open two foreground network map watchers sharing one subscription.
    let (collector_a, mut rx_a) = SnapshotCollector::new();
    let sub_a = phone.core.watch_network_map(collector_a.clone());
    let (collector_b, mut rx_b) = SnapshotCollector::new();
    let sub_b = phone.core.watch_network_map(collector_b.clone());

    let reporting_a = wait_for_history("Studio reporting NAS on A", &collector_a, &mut rx_a, |s| {
        s.coverage_summary == "1 of 1 server reporting"
            && s.coverage.iter().any(|c| {
                c.reporter_name == "Studio" && c.state == NetworkMapReporterCoverageState::Reporting
            })
            && s.remote_machines.iter().any(|m| m.name == "NAS")
            && !s.live_remote_detail_target_ids.is_empty()
    })
    .await;
    assert_eq!(reporting_a.coverage.len(), 1);
    assert_eq!(reporting_a.servers.len(), 1);
    assert_eq!(reporting_a.remote_machines[0].name, "NAS");
    assert_eq!(reporting_a.remote_machines[0].badge, "Discovered");
    let studio_id = reporting_a.coverage[0].reporter_id.clone();
    assert_eq!(
        phone.core.viewing_mode(&studio_id),
        RemoteViewingMode::ForegroundIdle,
        "remote network map subscription must never add active viewing demand"
    );

    let reporting_b = wait_for_history("Studio reporting NAS on B", &collector_b, &mut rx_b, |s| {
        s.coverage_summary == "1 of 1 server reporting"
            && s.remote_machines.iter().any(|m| m.name == "NAS")
    })
    .await;
    assert_eq!(reporting_b.coverage.len(), 1);

    // Reveal real scoped remote connection details for Studio -> NAS over the
    // existing connection.
    let detail_target = reporting_a
        .live_remote_detail_target_ids
        .first()
        .expect("live remote detail target")
        .clone();
    let loaded_detail = phone
        .core
        .network_map_remote_connection_details(detail_target.clone())
        .await;
    assert_eq!(loaded_detail.status, NetworkMapRemoteDetailStatus::Loaded);
    assert_eq!(loaded_detail.attribution_label, "Reported by Studio");

    // Invalid/unknown detail target is rejected uniformly with plain-English copy.
    let invalid_detail = phone
        .core
        .network_map_remote_connection_details("invalid-target".to_owned())
        .await;
    assert_eq!(
        invalid_detail.status,
        NetworkMapRemoteDetailStatus::ReferenceExpired
    );
    let note = invalid_detail.status_note.expect("status note present");
    assert!(!note.to_lowercase().contains("version"));
    assert!(!note.to_lowercase().contains("floor"));

    // Closing one foreground map while another remains open keeps reporting active.
    sub_a.cancel();
    assert_eq!(
        phone.core.viewing_mode(&studio_id),
        RemoteViewingMode::ForegroundIdle
    );

    // Closing the LAST foreground map immediately purges remote state and
    // rejects subsequent detail reveals while preserving local Studio evidence.
    sub_b.cancel();
    let after_last_departure = phone
        .core
        .network_map_remote_connection_details(detail_target)
        .await;
    assert_ne!(
        after_last_departure.status,
        NetworkMapRemoteDetailStatus::Loaded
    );

    // Re-opening a foreground map re-subscribes cleanly, and backgrounding
    // cancels subscriptions and clears remote state while preserving local
    // Studio evidence.
    let (collector_c, mut rx_c) = SnapshotCollector::new();
    let sub_c = phone.core.watch_network_map(collector_c.clone());
    let reporting_c = wait_for_history(
        "Studio reporting NAS again on C",
        &collector_c,
        &mut rx_c,
        |s| {
            s.coverage_summary == "1 of 1 server reporting"
                && s.remote_machines.iter().any(|m| m.name == "NAS")
        },
    )
    .await;

    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::Background);
    let backgrounded = wait_for_history("cleared on background", &collector_c, &mut rx_c, |s| {
        s.revision > reporting_c.revision
            && s.coverage_summary == "0 of 1 server reporting"
            && s.remote_machines.is_empty()
            && s.remote_relationships.is_empty()
            && s.live_remote_detail_target_ids.is_empty()
            && s.servers.iter().any(|srv| srv.name == "Studio")
    })
    .await;
    assert_eq!(backgrounded.servers.len(), 1);
    sub_c.cancel();
}

fn wifi_path(generation: u64, is_constrained: bool) -> NetworkPathUpdate {
    NetworkPathUpdate {
        generation,
        has_path: true,
        interface_signature: "en0:4:wifi,v4=1,v6=1".to_owned(),
        interfaces: vec![NetworkInterface {
            index: 4,
            name: "en0".to_owned(),
            kind: NetworkInterfaceKind::Wifi,
            is_vpn: false,
        }],
        gateways: vec!["192.168.1.1".to_owned()],
        supports_ipv4: true,
        supports_ipv6: true,
        has_vpn: false,
        is_expensive: false,
        is_constrained,
        unsatisfied_reason: NetworkUnsatisfiedReason::None,
    }
}

fn cellular_path(generation: u64, is_constrained: bool) -> NetworkPathUpdate {
    NetworkPathUpdate {
        generation,
        has_path: true,
        interface_signature: "pdp_ip0:9:cellular,v4=1,v6=1".to_owned(),
        interfaces: vec![NetworkInterface {
            index: 9,
            name: "pdp_ip0".to_owned(),
            kind: NetworkInterfaceKind::Cellular,
            is_vpn: false,
        }],
        gateways: vec!["10.0.0.1".to_owned()],
        supports_ipv4: true,
        supports_ipv6: true,
        has_vpn: false,
        is_expensive: true,
        is_constrained,
        unsatisfied_reason: NetworkUnsatisfiedReason::None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_windows_with_foreground_session_release_backup_demand_and_match_closed_map_transport()
{
    let studio = ServingServer::start("thin-netmap-two-win-studio").await;
    let gate = Gate::open(studio.serving_address()).await;
    let phone = Phone::new();

    // Pair Phone -> Studio through `gate` and wait for listing + standing
    // connection to settle with ZERO maps open.
    let invite = studio.invite(vec![Way::Direct(gate.address())]).await;
    let outcome = phone
        .window
        .confirm_pairing_reviewed(invite, "Studio".to_owned(), "Pocket".to_owned(), true)
        .await;
    assert_eq!(
        outcome,
        PairingOutcome::Paired {
            name: "Studio".to_owned()
        }
    );
    let studio_id = phone.servers().await.remotes[0].remote.clone();

    // Begin a real session on Studio so window 1 can view it in the foreground.
    let session_dir = tempfile::tempdir().expect("tempdir for session");
    let session_id = studio.begin(session_dir.path(), "hello").await;
    let session_ref = format!("{studio_id}/{session_id}");

    // Bind two windows to two foreground scenes.
    let win2 = phone.another_window();
    phone.window.bind_scene("scene-1".to_owned());
    win2.window.bind_scene("scene-2".to_owned());
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    phone
        .core
        .report_scene_state("scene-2".to_owned(), AppSceneState::ForegroundActive);
    phone.core.network_path_updated(wifi_path(1, false));
    // Wait for Studio's standing connection AND listing to finish settling
    // with ZERO maps open before comparing open-vs-closed transport counts.
    let _ = win2
        .listing_until(|l| l.active.iter().any(|r| r.session == session_ref))
        .await;
    let _ = phone
        .servers_until(|s| {
            s.remotes
                .iter()
                .any(|r| r.name == "Studio" && r.connection.selected_work_path.is_some())
        })
        .await;

    // Baseline with ZERO maps open: idle without session, zero extra dials.
    assert_eq!(
        phone.core.viewing_mode(&studio_id),
        RemoteViewingMode::ForegroundIdle
    );
    let dials_closed_idle = gate.dialled();
    let attempts_closed_idle = gate.attempted();

    // Open TWO network map watchers (simulating two windows inspecting the map)
    // alongside the foreground session in window 1.
    let (collector_a, mut rx_a) = SnapshotCollector::new();
    let sub_a = phone.core.watch_network_map(collector_a.clone());
    let (collector_b, mut rx_b) = SnapshotCollector::new();
    let sub_b = phone.core.watch_network_map(collector_b.clone());

    let _ = wait_for_history("Studio on map A", &collector_a, &mut rx_a, |s| {
        s.servers.iter().any(|srv| srv.name == "Studio")
    })
    .await;
    let _ = wait_for_history("Studio on map B", &collector_b, &mut rx_b, |s| {
        s.servers.iter().any(|srv| srv.name == "Studio")
    })
    .await;

    // Opening both maps adds zero viewing demand and zero extra dials/attempts
    // compared to closed-map idle baseline.
    assert_eq!(
        phone.core.viewing_mode(&studio_id),
        RemoteViewingMode::ForegroundIdle
    );
    assert_eq!(
        gate.dialled(),
        dials_closed_idle,
        "opening two network maps must not dial extra connections"
    );
    assert_eq!(
        gate.attempted(),
        attempts_closed_idle,
        "opening two network maps must not initiate extra transport attempts"
    );

    // Foreground session in window 1 independently elevates viewing demand
    // (permitting a validated backup).
    phone.window.set_visible_session(Some(session_ref.clone()));
    assert_eq!(
        phone.core.viewing_mode(&studio_id),
        RemoteViewingMode::ActiveViewing
    );

    // Leaving the session immediately drops viewing demand back to
    // ForegroundIdle (releasing backup retention) while BOTH maps stay open!
    phone.window.set_visible_session(None);
    assert_eq!(
        phone.core.viewing_mode(&studio_id),
        RemoteViewingMode::ForegroundIdle,
        "leaving the session must release backup viewing demand even while two maps stay open"
    );

    // Toggle Low Data Mode (`ConstraintsOnly`) while BOTH maps are open:
    // updates both maps with the Low Data Mode banner and triggers zero extra
    // dials compared to closed-map behaviour.
    let dials_before_low_data = gate.dialled();
    phone.core.network_path_updated(wifi_path(2, true));
    let low_data_a = wait_for_history("low data on A", &collector_a, &mut rx_a, |s| {
        s.low_data_mode && s.low_data_banner.is_some()
    })
    .await;
    let low_data_b = wait_for_history("low data on B", &collector_b, &mut rx_b, |s| {
        s.low_data_mode && s.low_data_banner.is_some()
    })
    .await;
    assert!(low_data_a.low_data_mode);
    assert!(low_data_b.low_data_mode);
    assert!(phone.core.is_low_data_mode());
    assert_eq!(
        phone.core.viewing_mode(&studio_id),
        RemoteViewingMode::ForegroundIdle
    );
    assert_eq!(
        gate.dialled(),
        dials_before_low_data,
        "Low Data Mode with maps open must not dial extra connections"
    );

    // Switching from Wi-Fi to cellular immediately marks both maps Refreshing
    // and invalidates stale local paths/backups while preserving Low Data Mode.
    phone.core.network_path_updated(cellular_path(3, true));
    let cell_a = wait_for_history("cellular refreshing on A", &collector_a, &mut rx_a, |s| {
        s.freshness == NetworkMapFreshness::Refreshing && s.low_data_mode
    })
    .await;
    let cell_b = wait_for_history("cellular refreshing on B", &collector_b, &mut rx_b, |s| {
        s.freshness == NetworkMapFreshness::Refreshing && s.low_data_mode
    })
    .await;
    assert!(cell_a.freshness_banner.is_some());
    assert!(cell_b.freshness_banner.is_some());

    sub_a.cancel();
    sub_b.cancel();
    // Transport viewing and Low Data Mode match closed-map behaviour after
    // closing both maps.
    assert!(phone.core.is_low_data_mode());
    assert_eq!(
        phone.core.viewing_mode(&studio_id),
        RemoteViewingMode::ForegroundIdle
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn background_last_map_withdraw_access_and_change_network_requires_fresh_authorised_snapshots()
 {
    let studio = ServingServer::start("thin-netmap-bg-studio").await;
    let gate = Gate::open(studio.serving_address()).await;
    let nas = ServingServer::start("thin-netmap-bg-nas").await;
    let phone = Phone::new();

    // Pair Studio -> NAS with mutual sharing so Studio reports NAS.
    studio.pair_with(&nas, "NAS").await;
    let nas_peers = nas.peers().await;
    let studio_fp_on_nas = nas_peers
        .first()
        .expect("Studio paired on NAS")
        .fingerprint
        .clone();
    studio.set_remote_network_sharing("NAS", true).await;
    nas.set_peer_network_sharing(&studio_fp_on_nas, true).await;
    studio.probe_remote("NAS").await;

    // Pair Phone -> Studio through `gate` with mutual sharing.
    let invite = studio
        .invite_reviewed(vec![Way::Direct(gate.address())])
        .await;
    let _ = phone.window.prepare_pairing(invite.clone()).await;
    let outcome = phone
        .window
        .confirm_pairing_reviewed(invite, "Studio".to_owned(), "Pocket".to_owned(), true)
        .await;
    assert_eq!(
        outcome,
        PairingOutcome::Paired {
            name: "Studio".to_owned()
        }
    );
    let phone_fp = phone.device().await.fingerprint;
    let studio_remote_id = phone.servers().await.remotes[0].remote.clone();
    phone
        .core
        .set_network_sharing(studio_remote_id.clone(), true)
        .await
        .expect("enable sharing");
    studio.set_peer_network_sharing(&phone_fp, true).await;

    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    phone.core.network_path_updated(wifi_path(1, false));
    // Wait for Studio's standing connection to settle before snapshotting
    // transport dial counts.
    let _ = phone
        .servers_until(|s| {
            s.remotes
                .iter()
                .any(|r| r.name == "Studio" && r.connection.selected_work_path.is_some())
        })
        .await;

    let (collector, mut rx) = SnapshotCollector::new();
    let sub = phone.core.watch_network_map(collector.clone());

    let before_bg = wait_for_history("Studio reporting NAS", &collector, &mut rx, |s| {
        s.coverage_summary == "1 of 1 server reporting"
            && s.remote_machines.iter().any(|m| m.name == "NAS")
            && !s.live_remote_detail_target_ids.is_empty()
    })
    .await;
    let stale_detail_target = before_bg.live_remote_detail_target_ids[0].clone();

    // Start a REAL in-flight detail fetch while the gate is muted so the
    // request enters flight BEFORE backgrounding and access withdrawal, then
    // unmute AFTER backgrounding + withdrawal and verify the late reply is
    // rejected!
    gate.mute_now();
    let core_for_inflight = Arc::clone(&phone.core);
    let target_for_inflight = stale_detail_target.clone();
    let inflight_detail = tokio::spawn(async move {
        core_for_inflight
            .network_map_remote_connection_details(target_for_inflight)
            .await
    });
    tokio::task::yield_now().await;

    // 1. Background the last map: remote topology & detail targets purge at once.
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::Background);
    let bg_cleared = wait_for_history("cleared on background", &collector, &mut rx, |s| {
        s.revision > before_bg.revision
            && s.remote_machines.is_empty()
            && s.live_remote_detail_target_ids.is_empty()
            && s.coverage_summary == "0 of 1 server reporting"
    })
    .await;

    // 2. While backgrounded: withdraw access on Studio, unmute the gate so the
    //    in-flight detail reply arrives late, AND switch networks from Wi-Fi
    //    to cellular with Low Data Mode enabled.
    studio
        .grant(&phone_fp, PeerGrant::new([], PostureCeiling::Routine))
        .await;
    gate.unmute_now();
    let inflight_result = tokio::time::timeout(Duration::from_secs(5), inflight_detail)
        .await
        .expect("in-flight detail request finished")
        .expect("in-flight detail task joined");
    assert_ne!(
        inflight_result.status,
        NetworkMapRemoteDetailStatus::Loaded,
        "in-flight detail reply arriving after backgrounding and withdrawal must be rejected"
    );
    phone.core.network_path_updated(cellular_path(2, true));

    // 3. Return to foreground: immediately shows Refreshing network with
    //    stale local observations, Low Data Mode active, and zero restored
    //    report-only machines.
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    let returned = wait_for_history("refreshing on return", &collector, &mut rx, |s| {
        s.revision > bg_cleared.revision
            && s.freshness == NetworkMapFreshness::Refreshing
            && s.freshness_banner
                .as_deref()
                .is_some_and(|b| b.contains("Refreshing network"))
            && s.low_data_mode
    })
    .await;
    assert!(returned.remote_machines.is_empty());
    assert!(returned.live_remote_detail_target_ids.is_empty());
    for srv in &returned.servers {
        for conn in &srv.connections {
            assert!(!conn.has_ready_backup);
        }
    }

    // 4. Pre-background / late detail target is rejected after withdrawal.
    let late_detail = phone
        .core
        .network_map_remote_connection_details(stale_detail_target)
        .await;
    assert_ne!(
        late_detail.status,
        NetworkMapRemoteDetailStatus::Loaded,
        "late pre-background detail target must be rejected after access withdrawal"
    );

    // 5. After fresh recovery sees Studio paused, Studio remains locally
    //    present as access paused while NAS stays purged.
    let paused_studio = wait_for_history("Studio access paused", &collector, &mut rx, |s| {
        s.servers
            .iter()
            .any(|srv| srv.name == "Studio" && srv.access_paused)
    })
    .await;
    assert!(paused_studio.remote_machines.is_empty());
    assert!(paused_studio.live_remote_detail_target_ids.is_empty());

    sub.cancel();
}
