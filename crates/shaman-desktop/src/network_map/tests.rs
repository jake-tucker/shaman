//! Automated tests for the desktop network map (`#1277`) at the viewer and model boundaries.

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::events::ManagedEvent;
use shaman_protocol::settings::SettingGroup;
use shaman_protocol::{
    ActiveConnectionDetail, BackupEvidence, BackupPathObservation, BackupPathState,
    BoundSubscription, ConnectionDirection, ConnectionWorkState, ListenerState,
    LiveConnectionRecord, LocalConnectivityHeartbeat, LocalConnectivitySnapshot,
    LocalDiscoveryAssociation, LocalDiscoveryCorroborationKind, LocalDiscoveryInferredGroup,
    LocalDiscoveryInterfaceGroup, LocalDiscoveryInterfaceKind, LocalDiscoveryPlatformSupport,
    LocalDiscoverySnapshot, LocalDiscoveryStanding, MissingConnectionEvidence, Origin,
    PathInstance, Peer, PeerActivePath, PeerGrant, PeerGrantPreset, PostureCeiling,
    RelayLegCarrier, Remote, RemoteConnectivitySnapshot, RemoteStatus, ServingPathKind,
    ServingStanding, StatedGrant, SubscriptionKind, UdpBindStatus, Way,
};

use super::model::{
    AccessStanding, DiscoveryLabelSource, EvidenceStanding, IncomingConnectivity, MapFilter,
    MapPresentation, MapSelection, NetworkMapWindow, OutgoingConnectivity,
};
use super::{MapTarget, NETWORK_MAP_BUTTON_KEY, detached_layout, view};
use crate::network_map::view::MAP_INSPECTOR_KEY;
use crate::platform::Platform;
use crate::run::{
    Ask,
    own::{OwnRequest, PassiveStandingUpdate},
};
use crate::testing::element;
use crate::testing::{Opening, asked, land, press, running, server};
use crate::theme::{self, Form};

type Replies = shaman_client_runtime::Replies<crate::run::Desktop>;

const OWN_FP: &str = "0000111122223333444455556666777788889999aaaabbbbccccddddeeeeffff";
const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";
const STUDIO_REPLACEMENT_FP: &str =
    "bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000aaaa1111";
const POCKET_FP: &str = "1111222233334444555566667777888899990000aaaabbbbccccddddeeeeffff";
const ARCHIVE_FP: &str = "9999888877776666555544443333222211110000ffffeeddccbbaa9988776655";

fn operate_grant() -> PeerGrant {
    PeerGrantPreset::Operate.grant()
}

fn paused_grant() -> PeerGrant {
    PeerGrant::new([], PostureCeiling::Routine)
}

fn make_remote(name: &str, fp: &str, status: RemoteStatus, grant: Option<PeerGrant>) -> Remote {
    let mut r = Remote {
        edit_revision: Default::default(),
        name: name.to_owned(),
        fingerprint: fp.to_owned(),
        ways: vec![
            Way::Direct("192.168.1.40:7443".parse().unwrap()),
            Way::Relay("relay.shaman.example".to_owned()),
        ],
        status,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    r.hear_grant(grant);
    r
}

fn make_peer(
    id: &str,
    name: &str,
    fp: &str,
    connected: bool,
    paths: Vec<PeerActivePath>,
    grant: PeerGrant,
) -> Peer {
    Peer {
        id: id.to_owned(),
        fingerprint: fp.to_owned(),
        name: name.to_owned(),
        behind: false,
        connected,
        saved_grant: None,
        grant_revision: 0,
        active_paths: paths,
        paired_at: None,
        last_seen_at: None,
        grant: StatedGrant::from(grant),
        identity: None,
        network_sharing: Default::default(),
    }
}

fn assert_only_passive_local_reads(asks: &[Ask]) {
    for ask in asks {
        assert!(
            matches!(
                ask,
                Ask::Own(
                    OwnRequest::ReadPassiveServingDiagnostics { .. }
                        | OwnRequest::SubscribeLocalConnectivity
                        | OwnRequest::UnsubscribeLocalConnectivity
                )
            ),
            "opening the network map must never send probes, dials, or discovery; got {ask:?}"
        );
    }
}

fn attach_with_pairings(
    remotes: Vec<Remote>,
    peers: Vec<Peer>,
) -> (Runtime<crate::window::Window>, Replies) {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    crate::testing::access_snapshot(&mut rt);
    land(
        &mut rt,
        server(ManagedEvent::OwnFingerprint(OWN_FP.to_owned())),
    );
    land(&mut rt, server(ManagedEvent::Remotes(remotes)));
    land(&mut rt, server(ManagedEvent::Peers(peers)));
    let _ = asked(&mut replies);
    (rt, replies)
}

#[test]
fn enter_from_sidebar_footer_preserves_landing_session_and_restores_focus_without_probes() {
    let studio = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let (mut rt, mut replies) = attach_with_pairings(vec![studio], Vec::new());

    rt.update(|w, tx| {
        crate::fixtures::landing_moved(w, Origin::Remote("Studio".to_owned()));
        w.focus_main_foot(tx);
    });
    rt.frame(1.0 / 60.0);
    let landing_before = rt.state.model.landing_origin().clone();
    let open_before = rt.state.model.open().route().cloned();

    // Enter from the sidebar footer button.
    press(&mut rt, NETWORK_MAP_BUTTON_KEY);
    assert!(rt.state.network_map_open());
    assert!(rt.find(view::MAP_ROOT_KEY).is_some());
    assert!(rt.find(view::MAP_GRAPH_KEY).is_some());
    assert!(rt.find(view::MAP_INSPECTOR_KEY).is_some());

    // Landing and session are preserved; opening the map may only read the passive loopback snapshot and must never
    // trigger probes, dials, or discovery.
    assert_eq!(rt.state.model.landing_origin(), &landing_before);
    assert_eq!(rt.state.model.open().route().cloned(), open_before);
    let asks = asked(&mut replies);
    assert!(!asks.is_empty());
    assert_only_passive_local_reads(&asks);

    // Close the network map and verify landing, session, and return focus are restored.
    press(&mut rt, view::MAP_CLOSE_KEY);
    assert!(!rt.state.network_map_open());
    assert_eq!(rt.state.model.landing_origin(), &landing_before);
    assert_eq!(rt.state.model.open().route().cloned(), open_before);
    let close_asks = asked(&mut replies);
    assert!(
        matches!(
            close_asks.as_slice(),
            [Ask::Own(OwnRequest::UnsubscribeLocalConnectivity)]
        ),
        "closing last map window should only unsubscribe the local stream; got {close_asks:?}"
    );
}

#[test]
fn enter_from_command_palette_opens_network_map_without_probes() {
    let studio = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let (mut rt, mut replies) = attach_with_pairings(vec![studio], Vec::new());

    rt.update(|w, tx| {
        w.toggle_palette(tx);
        w.model.command_palette_mut().set_query("network map");
    });
    rt.frame(1.0 / 60.0);
    let row_key = crate::palette::palette_row_key(SemanticCommandId::NetworkMapToggle);
    assert!(
        rt.find(&row_key).is_some(),
        "network map command must be listed in the desktop command palette"
    );

    press(&mut rt, &row_key);
    assert!(rt.state.network_map_open());
    assert!(rt.find(view::MAP_ROOT_KEY).is_some());
    assert_only_passive_local_reads(&asked(&mut replies));
}

#[test]
fn enter_from_paired_remote_and_peer_settings_buttons_selects_exact_direction_and_restores_settings()
 {
    let studio = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let studio_peer = make_peer(
        "peer-studio",
        "studio.local",
        STUDIO_FP,
        true,
        vec![PeerActivePath::new(ServingPathKind::DirectQuic, 1)],
        operate_grant(),
    );
    let (mut rt, mut replies) = attach_with_pairings(vec![studio], vec![studio_peer]);

    // Open Settings -> Remote access and press the actual "Show on network map" button on the
    // paired remote card.
    rt.update(|w, tx| {
        w.open_settings(tx);
        w.settings.group = SettingGroup::RemoteAccess;
        w.land_passive_serving_diagnostics(
            Some(1),
            Some(1),
            PassiveStandingUpdate::Unchanged,
            Vec::new(),
        );
    });
    rt.frame(1.0 / 60.0);
    let _ = asked(&mut replies);

    rt.update(|w, _| {
        w.settings.peers.manage(STUDIO_FP.to_owned());
    });
    rt.frame(0.);
    let remote_btn_key = crate::settings::serving::remote_part_key("Studio", "show-on-map");
    rt.update(|_, tx| {
        tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, remote_btn_key.clone());
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find(&remote_btn_key).is_some(),
        "remote card must render its Show on network map button"
    );
    press(&mut rt, &remote_btn_key);
    assert!(rt.state.network_map_open());
    assert!(!rt.state.settings.is_open());
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        MapSelection::Outgoing {
            fingerprint: STUDIO_FP.to_owned(),
            alias: "Studio".to_owned(),
        }
    );
    let asks = asked(&mut replies);
    assert!(!asks.is_empty());
    assert_only_passive_local_reads(&asks);

    // Closing returns to settings.
    press(&mut rt, view::MAP_CLOSE_KEY);
    assert!(!rt.state.network_map_open());
    assert!(rt.state.settings.is_open());

    // Now press the actual "Show on network map" button on the paired peer card.
    let peer_btn_key = crate::settings::peers::part_key("peer-studio", "show-on-map");
    assert_eq!(rt.state.settings.group, SettingGroup::RemoteAccess);
    rt.update(|_, tx| {
        tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, peer_btn_key.clone());
    });
    rt.frame(1.0 / 60.0);
    let _ = asked(&mut replies);
    assert!(
        rt.find(&peer_btn_key).is_some(),
        "peer card must render its Show on network map button"
    );
    press(&mut rt, &peer_btn_key);
    assert!(rt.state.network_map_open());
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        MapSelection::Incoming {
            fingerprint: STUDIO_FP.to_owned(),
            peer_id: "peer-studio".to_owned(),
        }
    );
    let asks = asked(&mut replies);
    assert!(!asks.is_empty());
    assert_only_passive_local_reads(&asks);
}

#[test]
fn closing_network_map_restores_issues_and_metrics_views() {
    let (mut rt, _replies) = attach_with_pairings(Vec::new(), Vec::new());

    // Open Issues -> open Network map -> close Network map -> Issues is restored.
    rt.update(|w, tx| {
        w.open_issues(tx);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.issues_open());

    rt.update(|w, tx| w.open_network_map(tx));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.network_map_open());
    assert!(!rt.state.issues_open());

    press(&mut rt, view::MAP_CLOSE_KEY);
    assert!(!rt.state.network_map_open());
    assert!(rt.state.issues_open());

    // Open Metrics -> open Network map -> close Network map -> Metrics is restored.
    rt.update(|w, _| w.open_metrics());
    rt.frame(1.0 / 60.0);
    assert!(rt.state.metrics.is_open());

    rt.update(|w, tx| w.open_network_map(tx));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.network_map_open());
    assert!(!rt.state.metrics.is_open());

    press(&mut rt, view::MAP_CLOSE_KEY);
    assert!(!rt.state.network_map_open());
    assert!(rt.state.metrics.is_open());
}

#[test]
fn groups_by_full_identity_keeps_opposite_directions_independent_and_distinguishes_unknown_idle_connected()
 {
    let studio_out = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    // Same machine family but DIFFERENT full fingerprint: must be a separate identity node.
    let studio_replaced = make_remote(
        "Studio-new",
        STUDIO_REPLACEMENT_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    // Incoming peer sharing STUDIO_FP: connected AND paused access simultaneously.
    let studio_in = make_peer(
        "peer-studio",
        "studio.local",
        STUDIO_FP,
        true,
        vec![PeerActivePath::new(ServingPathKind::DirectQuic, 1)],
        paused_grant(),
    );

    let (mut rt, _replies) =
        attach_with_pairings(vec![studio_out, studio_replaced], vec![studio_in]);
    rt.update(|w, tx| w.open_network_map(tx));
    rt.frame(1.0 / 60.0);

    // 1. Before passive loopback diagnostics land, outgoing pairings with saved ways MUST be
    //    Unknown ("Not yet observed"), NEVER Idle and NEVER Connected.
    let snap = rt.state.network_map.snapshot();
    assert_eq!(
        snap.machines.len(),
        2,
        "must group strictly by full fingerprint"
    );
    let studio = snap.machine(STUDIO_FP).expect("original studio identity");
    assert_eq!(studio.outgoing.len(), 1);
    assert_eq!(studio.incoming.len(), 1);
    assert_eq!(studio.outgoing[0].saved_ways.len(), 2);
    assert_eq!(
        studio.outgoing[0].connectivity,
        OutgoingConnectivity::Unknown
    );
    assert_eq!(
        studio.outgoing[0].access,
        AccessStanding::Allowed {
            summary: operate_grant().summary(),
            redacted: shaman_client_model::connectivity::RedactedAccessCategory::Allowed,
        }
    );
    // Incoming direction is independent: Connected AND Paused simultaneously.
    assert_eq!(
        studio.incoming[0].connectivity,
        IncomingConnectivity::Connected {
            active_paths: vec!["Direct · QUIC".to_owned()]
        }
    );
    assert_eq!(studio.incoming[0].access, AccessStanding::Paused);

    // 2. When passive loopback diagnostics land with an active connection for Studio and none for
    //    Studio-new, Studio becomes Connected while Studio-new (with saved ways!) becomes Idle.
    let mut connected_obs = RemoteConnectivitySnapshot {
        remote: "Studio".to_owned(),
        ..Default::default()
    };
    connected_obs.selected_work_path = Some(ServingPathKind::DirectQuic);
    connected_obs.connections.push(ActiveConnectionDetail {
        path: ServingPathKind::DirectQuic,
        connections: 1,
        carrying_selected_work: true,
        this_device_carrier: None,
        remote_carrier: None,
    });
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(1),
            Some(1),
            PassiveStandingUpdate::Unchanged,
            vec![connected_obs],
        );
    });
    rt.frame(1.0 / 60.0);

    let snap = rt.state.network_map.snapshot();
    assert_eq!(
        snap.outgoing(STUDIO_FP, "Studio").unwrap().connectivity,
        OutgoingConnectivity::Connected {
            path_summary: "Direct · QUIC".to_owned(),
            is_relay: false,
        }
    );
    let replaced = snap
        .machine(STUDIO_REPLACEMENT_FP)
        .expect("replacement identity");
    assert_eq!(replaced.outgoing[0].saved_ways.len(), 2);
    assert_eq!(
        replaced.outgoing[0].connectivity,
        OutgoingConnectivity::Idle,
        "saved ways must never infer a live connection once passive diagnostics confirm no active connection"
    );
    assert!(replaced.incoming.is_empty());
}

#[test]
fn distinguishes_unavailable_evidence_empty_pairings_idle_and_paused() {
    // 1. Before Remotes or Peers arrive -> EvidenceStanding::Unavailable.
    let mut rt = Opening::new().open().rt;
    let _replies = running(&mut rt);
    rt.update(|w, tx| w.open_network_map(tx));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.network_map.snapshot().evidence,
        EvidenceStanding::Unavailable
    );
    assert!(rt.find(view::MAP_EVIDENCE_BANNER_KEY).is_some());

    // 2. Empty Remotes + empty Peers -> Complete evidence, zero pairings.
    land(&mut rt, server(ManagedEvent::Remotes(Vec::new())));
    land(&mut rt, server(ManagedEvent::Peers(Vec::new())));
    assert_eq!(
        rt.state.network_map.snapshot().evidence,
        EvidenceStanding::Complete
    );
    assert!(rt.find(view::MAP_EVIDENCE_BANNER_KEY).is_none());
    assert!(rt.find(view::MAP_EMPTY_KEY).is_some());

    // 3. Populate Idle (after passive diagnostics), Unavailable, and Paused pairings.
    let idle = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let unavailable = make_remote("Archive", ARCHIVE_FP, RemoteStatus::Unavailable, None);
    let paused = make_remote(
        "Pocket",
        POCKET_FP,
        RemoteStatus::Available,
        Some(paused_grant()),
    );
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![idle, unavailable, paused])),
    );
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(1),
            Some(1),
            PassiveStandingUpdate::Unchanged,
            Vec::new(),
        );
    });
    rt.frame(1.0 / 60.0);

    let snap = rt.state.network_map.snapshot();
    assert_eq!(
        snap.outgoing(STUDIO_FP, "Studio").unwrap().connectivity,
        OutgoingConnectivity::Idle
    );
    assert_eq!(
        snap.outgoing(ARCHIVE_FP, "Archive").unwrap().connectivity,
        OutgoingConnectivity::Unavailable
    );
    assert_eq!(
        snap.outgoing(POCKET_FP, "Pocket").unwrap().access,
        AccessStanding::Paused
    );
}

#[test]
fn keeps_selection_across_graph_and_list_and_filters_independently() {
    let studio = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let pocket = make_peer(
        "peer-pocket",
        "Pocket",
        POCKET_FP,
        true,
        vec![PeerActivePath::new(ServingPathKind::DirectQuic, 1)],
        paused_grant(),
    );
    let (mut rt, _replies) = attach_with_pairings(vec![studio], vec![pocket]);
    rt.update(|w, tx| w.open_network_map(tx));
    rt.frame(1.0 / 60.0);

    // Switch to List and select Studio's outgoing pairing.
    rt.update(|w, _| {
        let snap = w.network_map.snapshot().clone();
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .set_presentation(MapPresentation::List, &snap);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find(view::MAP_LIST_KEY).is_some());
    press(&mut rt, &view::list_outgoing_key(STUDIO_FP, "Studio"));

    let expected = MapSelection::Outgoing {
        fingerprint: STUDIO_FP.to_owned(),
        alias: "Studio".to_owned(),
    };
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        expected
    );

    // Switch back to Graph: exact selection is preserved.
    rt.update(|w, _| {
        let snap = w.network_map.snapshot().clone();
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .set_presentation(MapPresentation::Graph, &snap);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find(view::MAP_GRAPH_KEY).is_some());
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        expected
    );

    // Filter to Paused in List view: Pocket appears, Studio does not; Clear filters restores both.
    rt.update(|w, _| {
        let snap = w.network_map.snapshot().clone();
        let m = w.network_map.window_mut(&MapTarget::InPlace).unwrap();
        m.set_presentation(MapPresentation::List, &snap);
        m.set_filter(MapFilter::Paused, &snap);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find(&view::list_machine_key(POCKET_FP)).is_some());
    assert!(rt.find(&view::list_machine_key(STUDIO_FP)).is_none());

    press(&mut rt, view::MAP_CLEAR_FILTERS_KEY);
    assert!(rt.find(&view::list_machine_key(STUDIO_FP)).is_some());
    assert!(rt.find(&view::list_machine_key(POCKET_FP)).is_some());
}

#[test]
fn separate_window_keeps_independent_navigation_selection_viewport_and_presentation() {
    let studio = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let pocket = make_peer(
        "peer-pocket",
        "Pocket",
        POCKET_FP,
        true,
        vec![PeerActivePath::new(ServingPathKind::DirectQuic, 1)],
        paused_grant(),
    );
    let (mut rt, mut replies) = attach_with_pairings(vec![studio], vec![pocket]);

    rt.update(|w, tx| {
        w.land_passive_serving_diagnostics(
            Some(1),
            Some(1),
            PassiveStandingUpdate::Unchanged,
            Vec::new(),
        );
        w.open_network_map(tx);
    });
    rt.frame(1.0 / 60.0);
    let _ = asked(&mut replies);

    // Open a separate network map window from the in-place map.
    let detached_key = {
        let mut created = None;
        rt.update(|w, tx| {
            created = w.open_network_map_window(&MapTarget::InPlace, tx);
        });
        created.expect("detached network map window should open")
    };
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.network_map.detached_keys(),
        vec![detached_key.clone()]
    );
    let asks = asked(&mut replies);
    assert!(
        asks.is_empty(),
        "opening a second map window while one is already open must share the active subscription without duplicate requests; got {asks:?}"
    );

    // Focus selection on in-place window vs mutate detached window independently.
    rt.update(|w, tx| {
        let snap = w.network_map.snapshot().clone();
        let in_place = w.network_map.window_mut(&MapTarget::InPlace).unwrap();
        in_place.fit_all(&snap, tx);
        in_place.select(
            MapSelection::Outgoing {
                fingerprint: STUDIO_FP.to_owned(),
                alias: "Studio".to_owned(),
            },
            &snap,
        );
        in_place.focus_selection(&snap, tx);

        let detached = w
            .network_map
            .window_mut(&MapTarget::Detached(detached_key.clone()))
            .unwrap();
        detached.set_presentation(MapPresentation::List, &snap);
        detached.select(
            MapSelection::Incoming {
                fingerprint: POCKET_FP.to_owned(),
                peer_id: "peer-pocket".to_owned(),
            },
            &snap,
        );
    });
    rt.frame(1.0 / 60.0);

    let in_place = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
    let detached = rt
        .state
        .network_map
        .window(&MapTarget::Detached(detached_key.clone()))
        .unwrap();
    assert_eq!(in_place.presentation, MapPresentation::Graph);
    assert_eq!(detached.presentation, MapPresentation::List);
    assert_eq!(
        in_place.selection,
        MapSelection::Outgoing {
            fingerprint: STUDIO_FP.to_owned(),
            alias: "Studio".to_owned(),
        }
    );
    assert_eq!(
        detached.selection,
        MapSelection::Incoming {
            fingerprint: POCKET_FP.to_owned(),
            peer_id: "peer-pocket".to_owned(),
        }
    );

    // Step Back via semantic chord (Alt+Left) on the in-place window, then Forward (Alt+Right);
    // detached window stays untouched.
    let alt_left = KeyEvent {
        key: Key::Left,
        mods: Mods {
            alt: true,
            ..Mods::default()
        },
    };
    let alt_right = KeyEvent {
        key: Key::Right,
        mods: Mods {
            alt: true,
            ..Mods::default()
        },
    };
    rt.update(|w, tx| {
        assert!(w.handle_network_map_key(&alt_left, tx));
    });
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        MapSelection::ThisMachine
    );
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::Detached(detached_key.clone()))
            .unwrap()
            .selection,
        MapSelection::Incoming {
            fingerprint: POCKET_FP.to_owned(),
            peer_id: "peer-pocket".to_owned(),
        }
    );

    rt.update(|w, tx| {
        assert!(w.handle_network_map_key(&alt_right, tx));
    });
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        MapSelection::Outgoing {
            fingerprint: STUDIO_FP.to_owned(),
            alias: "Studio".to_owned(),
        }
    );

    // When the map's search field holds focus, Alt+Left / Alt+Right must pass through for word
    // movement instead of stepping Back/Forward.
    rt.update(|w, tx| {
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .search
            .focused = true;
        assert!(!w.handle_network_map_key(&alt_left, tx));
        assert!(!w.handle_network_map_key(&alt_right, tx));
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .search
            .focused = false;
    });
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        MapSelection::Outgoing {
            fingerprint: STUDIO_FP.to_owned(),
            alias: "Studio".to_owned(),
        }
    );

    // Verify the real `detached_layout` builds cleanly at both wide (>= 720pt) and narrow (< 720pt)
    // widths.
    let kit = theme::styles(rt.state.theme, Form::Dark).kit;
    let target = MapTarget::Detached(detached_key);
    let _wide = detached_layout(&rt.state, &target, 1120.0, &kit);
    let _narrow = detached_layout(&rt.state, &target, 640.0, &kit);
}

#[test]
fn handles_renamed_aliases_and_removal_cleanly() {
    let studio = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let studio_peer = make_peer(
        "peer-studio",
        "studio.local",
        STUDIO_FP,
        false,
        Vec::new(),
        operate_grant(),
    );
    let (mut rt, _replies) = attach_with_pairings(vec![studio], vec![studio_peer]);

    rt.update(|w, tx| {
        w.open_network_map_for_remote("Studio", tx);
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .record_node_position(STUDIO_FP, [420.0, 120.0]);
    });
    rt.frame(1.0 / 60.0);

    // Rename "Studio" -> "Studio Desk" under the same full fingerprint.
    let renamed = make_remote(
        "Studio Desk",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    land(&mut rt, server(ManagedEvent::Remotes(vec![renamed])));
    let m = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
    assert_eq!(
        m.selection,
        MapSelection::Outgoing {
            fingerprint: STUDIO_FP.to_owned(),
            alias: "Studio Desk".to_owned(),
        }
    );
    assert_eq!(
        m.manual_positions.get(STUDIO_FP),
        Some(&[420.0, 120.0]),
        "renaming an alias preserves manual placement for that identity"
    );

    // Remove the outgoing pairing while the incoming peer for the same identity remains.
    land(&mut rt, server(ManagedEvent::Remotes(Vec::new())));
    let m = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
    assert_eq!(
        m.selection,
        MapSelection::Machine {
            fingerprint: STUDIO_FP.to_owned(),
            alias: None,
        }
    );
    assert!(m.notice.is_some());

    // Remove the incoming peer too: falls back to ThisMachine and drops manual position.
    land(&mut rt, server(ManagedEvent::Peers(Vec::new())));
    let m = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
    assert_eq!(m.selection, MapSelection::ThisMachine);
    assert!(!m.manual_positions.contains_key(STUDIO_FP));
}

#[test]
fn reopening_map_refreshes_passive_snapshot_and_reconnect_clears_stale_connected() {
    let studio = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let (mut rt, mut replies) = attach_with_pairings(vec![studio], Vec::new());

    // First open requests passive loopback diagnostics and subscribes to local updates.
    press(&mut rt, NETWORK_MAP_BUTTON_KEY);
    let asks = asked(&mut replies);
    assert!(!asks.is_empty());
    assert_only_passive_local_reads(&asks);

    // Land a passive observation showing Studio connected.
    let mut connected_obs = RemoteConnectivitySnapshot {
        remote: "Studio".to_owned(),
        ..Default::default()
    };
    connected_obs.selected_work_path = Some(ServingPathKind::DirectQuic);
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(1),
            Some(1),
            PassiveStandingUpdate::Unchanged,
            vec![connected_obs],
        );
    });
    assert_eq!(
        rt.state
            .network_map
            .snapshot()
            .outgoing(STUDIO_FP, "Studio")
            .unwrap()
            .connectivity,
        OutgoingConnectivity::Connected {
            path_summary: "Direct · QUIC".to_owned(),
            is_relay: false,
        }
    );

    // Close and reopen: must request a fresh passive loopback snapshot, and an empty fresh
    // snapshot must clear the previous Connected state back to Idle.
    press(&mut rt, view::MAP_CLOSE_KEY);
    let _ = asked(&mut replies);
    press(&mut rt, NETWORK_MAP_BUTTON_KEY);
    let asks = asked(&mut replies);
    assert!(!asks.is_empty());
    assert_only_passive_local_reads(&asks);

    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(2),
            Some(2),
            PassiveStandingUpdate::Unchanged,
            Vec::new(),
        );
    });
    assert_eq!(
        rt.state
            .network_map
            .snapshot()
            .outgoing(STUDIO_FP, "Studio")
            .unwrap()
            .connectivity,
        OutgoingConnectivity::Idle
    );

    // Reconnecting to the local server resets cached passive connectivity back to Unknown.
    rt.update(|w, _| {
        w.settings.serving.reset_passive_connectivity();
        w.reconcile_network_map();
    });
    assert_eq!(
        rt.state
            .network_map
            .snapshot()
            .outgoing(STUDIO_FP, "Studio")
            .unwrap()
            .connectivity,
        OutgoingConnectivity::Unknown
    );
}

#[test]
fn renders_cleanly_on_mac_windows_and_linux() {
    for platform in [Platform::Mac, Platform::Windows, Platform::Linux] {
        for form in [Form::Light, Form::Dark] {
            let mut rt = Opening::new().os(form).open().rt;
            crate::testing::pose(&mut rt, "network-map");
            // Set platform AFTER posing so `attached(w, Platform::current())` does not overwrite it.
            rt.update(|w, _| w.platform = platform);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.platform, platform);
            assert!(
                rt.find(view::MAP_GRAPH_KEY).is_some(),
                "graph should render on {platform:?} ({form:?})"
            );
            assert!(
                rt.find(view::MAP_INSPECTOR_KEY).is_some(),
                "inspector should render on {platform:?} ({form:?})"
            );

            crate::testing::pose(&mut rt, "network-map-list");
            rt.update(|w, _| w.platform = platform);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.platform, platform);
            assert!(
                rt.find(view::MAP_LIST_KEY).is_some(),
                "list should render on {platform:?} ({form:?})"
            );
        }
    }
}
fn standing_with_discovery(local_discovery: LocalDiscoverySnapshot) -> ServingStanding {
    ServingStanding {
        enabled: true,
        listener: ListenerState::Off,
        hostnames: Vec::new(),
        discovery: true,
        opens_network_listener: false,
        udp_listener: UdpBindStatus::Off,
        forwarding_warnings: Vec::new(),
        local_discovery,
    }
}

fn collect_all_text(rt: &Runtime<crate::window::Window>, root_key: &str) -> String {
    let mut out = String::new();
    if let Some(root) = crate::testing::find(rt, root_key) {
        if let Some(t) = root.text {
            out.push_str(&t);
            out.push('\n');
        }
        if let Some(l) = root.label {
            out.push_str(&l);
            out.push('\n');
        }
    }
    for el in crate::testing::within(rt, root_key) {
        if let Some(t) = el.text {
            out.push_str(&t);
            out.push('\n');
        }
        if let Some(l) = el.label {
            out.push_str(&l);
            out.push('\n');
        }
    }
    out
}

#[test]
fn local_discovery_groups_coexist_with_relay_path_and_keep_one_machine_with_all_associations() {
    let studio = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let pocket = make_remote(
        "Pocket",
        POCKET_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let (mut rt, mut replies) = attach_with_pairings(vec![studio, pocket], Vec::new());

    // Open the network map: must only read passive local diagnostics and subscribe to the
    // passive loopback connectivity stream (no probes or discovery).
    press(&mut rt, NETWORK_MAP_BUTTON_KEY);
    let asks = asked(&mut replies);
    assert_eq!(asks.len(), 2);
    assert_only_passive_local_reads(&asks);

    // Deliver a passive loopback snapshot where Studio is actively using a Shaman relay
    // while accepted local discovery announcements see Studio on both Ethernet and Wi-Fi
    // (plus an unpaired identity that must be ignored).
    let relay_obs = RemoteConnectivitySnapshot {
        remote: "Studio".to_owned(),
        selected_work_path: Some(ServingPathKind::RelayQuic),
        connections: vec![ActiveConnectionDetail {
            path: ServingPathKind::RelayQuic,
            connections: 1,
            carrying_selected_work: true,
            this_device_carrier: None,
            remote_carrier: None,
        }],
        ..Default::default()
    };
    let discovery = LocalDiscoverySnapshot {
        standing: LocalDiscoveryStanding::Active,
        browse_generation: 1,
        correlation_support: LocalDiscoveryPlatformSupport::PendingHardwareVerification,
        inferred_groups: Vec::new(),
        groups: vec![
            LocalDiscoveryInterfaceGroup {
                interface_index: 4,
                interface_name: "en0".to_owned(),
                interface_kind: LocalDiscoveryInterfaceKind::PhysicalEthernet,
                interface_description: Some("Ethernet".to_owned()),
                wifi_name: None,
                browse_generation: 1,
                continuity_generation: 1,
                freshest_age_ms: 4_000,
                associations: vec![
                    LocalDiscoveryAssociation {
                        fingerprint: STUDIO_FP.to_owned(),
                        remote_name: "Studio".to_owned(),
                        age_ms: 4_000,
                        expires_in_ms: 56_000,
                    },
                    LocalDiscoveryAssociation {
                        fingerprint: "unpaired-ffffffffffffffffffffffffffffffff".to_owned(),
                        remote_name: "Stranger".to_owned(),
                        age_ms: 1_000,
                        expires_in_ms: 59_000,
                    },
                ],
            },
            LocalDiscoveryInterfaceGroup {
                interface_index: 9,
                interface_name: "en1".to_owned(),
                interface_kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
                interface_description: Some("Wi-Fi".to_owned()),
                wifi_name: Some("Studio Wi-Fi".to_owned()),
                browse_generation: 1,
                continuity_generation: 1,
                freshest_age_ms: 7_000,
                associations: vec![
                    LocalDiscoveryAssociation {
                        fingerprint: STUDIO_FP.to_owned(),
                        remote_name: "Studio".to_owned(),
                        age_ms: 7_000,
                        expires_in_ms: 53_000,
                    },
                    LocalDiscoveryAssociation {
                        fingerprint: POCKET_FP.to_owned(),
                        remote_name: "Pocket".to_owned(),
                        age_ms: 12_000,
                        expires_in_ms: 48_000,
                    },
                ],
            },
        ],
    };
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(1),
            Some(1),
            PassiveStandingUpdate::Loaded(standing_with_discovery(discovery)),
            vec![relay_obs],
        );
    });
    rt.frame(1.0 / 60.0);

    // One machine node per paired identity with all supported associations; unpaired ignored.
    let snap = rt.state.network_map.snapshot();
    assert_eq!(snap.machines.len(), 2);
    assert_eq!(snap.discovery_groups.len(), 2);
    let studio_node = snap.machine(STUDIO_FP).unwrap();
    assert_eq!(studio_node.discovery_associations.len(), 2);
    assert_eq!(
        studio_node.outgoing[0].connectivity,
        OutgoingConnectivity::Connected {
            path_summary: "Relay · QUIC".to_owned(),
            is_relay: true,
        }
    );

    // Graph shows the discovery groups strip with age and uncertainty.
    assert!(rt.find(view::MAP_DISCOVERY_GROUPS_KEY).is_some());
    let strip_text = collect_all_text(&rt, view::MAP_DISCOVERY_GROUPS_KEY);
    assert!(strip_text.contains("Ethernet"), "strip: {strip_text}");
    assert!(strip_text.contains("Studio Wi-Fi"), "strip: {strip_text}");
    assert!(strip_text.contains("4s ago"), "strip: {strip_text}");
    assert!(
        strip_text.contains("does not establish physical LAN membership"),
        "strip: {strip_text}"
    );
    assert!(!strip_text.contains("Stranger"), "unpaired must not appear");

    // Select the Ethernet group from the graph strip and inspect it.
    press(&mut rt, &view::graph_group_key("lan:1:4"));
    let inspector_text = collect_all_text(&rt, view::MAP_INSPECTOR_KEY);
    assert!(
        inspector_text.contains("Ethernet"),
        "inspector: {inspector_text}"
    );
    assert!(
        inspector_text.contains("4s ago"),
        "inspector: {inspector_text}"
    );
    assert!(
        inspector_text.contains("Relay · QUIC"),
        "relay path must remain visible within discovery group: {inspector_text}"
    );
    assert!(
        inspector_text.contains("Does not establish physical LAN membership"),
        "inspector: {inspector_text}"
    );

    // Switch to List presentation: selection preserved, groups and one machine card shown.
    rt.update(|w, _| {
        let snap = w.network_map.snapshot().clone();
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .set_presentation(MapPresentation::List, &snap);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find(view::MAP_LIST_DISCOVERY_KEY).is_some());
    let list_text = collect_all_text(&rt, view::MAP_LIST_KEY);
    assert!(list_text.contains("Ethernet"), "list: {list_text}");
    assert!(list_text.contains("Studio Wi-Fi"), "list: {list_text}");
    assert!(
        list_text.contains("Discovered locally:"),
        "list: {list_text}"
    );
    assert!(
        list_text.contains("active work may still use a Shaman relay"),
        "list: {list_text}"
    );
    assert!(
        asked(&mut replies).is_empty(),
        "no extra network work on inspection"
    );
}

#[test]
fn local_discovery_label_precedence_duplicate_names_and_local_rename_without_prompts() {
    let studio = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let (mut rt, mut replies) = attach_with_pairings(vec![studio], Vec::new());
    press(&mut rt, NETWORK_MAP_BUTTON_KEY);
    let _ = asked(&mut replies);

    // Three interfaces testing Wi-Fi name, interface description, safe fallback,
    // plus a duplicate Wi-Fi name on another interface that must stay separate.
    let discovery = LocalDiscoverySnapshot {
        standing: LocalDiscoveryStanding::Active,
        browse_generation: 1,
        correlation_support: LocalDiscoveryPlatformSupport::PendingHardwareVerification,
        inferred_groups: Vec::new(),
        groups: vec![
            LocalDiscoveryInterfaceGroup {
                interface_index: 4,
                interface_name: "en0".to_owned(),
                interface_kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
                interface_description: Some("Wi-Fi".to_owned()),
                wifi_name: Some("Office".to_owned()),
                browse_generation: 1,
                continuity_generation: 1,
                freshest_age_ms: 2_000,
                associations: vec![LocalDiscoveryAssociation {
                    fingerprint: STUDIO_FP.to_owned(),
                    remote_name: "Studio".to_owned(),
                    age_ms: 2_000,
                    expires_in_ms: 58_000,
                }],
            },
            LocalDiscoveryInterfaceGroup {
                interface_index: 5,
                interface_name: "en1".to_owned(),
                interface_kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
                interface_description: Some("Wi-Fi 2".to_owned()),
                wifi_name: Some("Office".to_owned()),
                browse_generation: 1,
                continuity_generation: 1,
                freshest_age_ms: 3_000,
                associations: vec![LocalDiscoveryAssociation {
                    fingerprint: STUDIO_FP.to_owned(),
                    remote_name: "Studio".to_owned(),
                    age_ms: 3_000,
                    expires_in_ms: 57_000,
                }],
            },
            LocalDiscoveryInterfaceGroup {
                interface_index: 6,
                interface_name: "eth0".to_owned(),
                interface_kind: LocalDiscoveryInterfaceKind::PhysicalEthernet,
                interface_description: Some("USB-C Ethernet".to_owned()),
                wifi_name: None,
                browse_generation: 1,
                continuity_generation: 1,
                freshest_age_ms: 4_000,
                associations: vec![LocalDiscoveryAssociation {
                    fingerprint: STUDIO_FP.to_owned(),
                    remote_name: "Studio".to_owned(),
                    age_ms: 4_000,
                    expires_in_ms: 56_000,
                }],
            },
            LocalDiscoveryInterfaceGroup {
                interface_index: 7,
                interface_name: String::new(),
                interface_kind: LocalDiscoveryInterfaceKind::Unknown,
                interface_description: None,
                wifi_name: None,
                browse_generation: 1,
                continuity_generation: 1,
                freshest_age_ms: 5_000,
                associations: vec![LocalDiscoveryAssociation {
                    fingerprint: STUDIO_FP.to_owned(),
                    remote_name: "Studio".to_owned(),
                    age_ms: 5_000,
                    expires_in_ms: 55_000,
                }],
            },
        ],
    };
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(1),
            Some(1),
            PassiveStandingUpdate::Loaded(standing_with_discovery(discovery)),
            Vec::new(),
        );
    });
    rt.frame(1.0 / 60.0);

    let snap = rt.state.network_map.snapshot();
    assert_eq!(
        snap.discovery_groups.len(),
        4,
        "duplicate names must never merge"
    );
    let g4 = snap.discovery_group("lan:1:4").unwrap();
    let g5 = snap.discovery_group("lan:1:5").unwrap();
    let g6 = snap.discovery_group("lan:1:6").unwrap();
    let g7 = snap.discovery_group("lan:1:7").unwrap();
    assert_eq!(g4.label_source, DiscoveryLabelSource::WifiName);
    assert!(g4.has_duplicate_label);
    assert_ne!(
        g4.display_label, g5.display_label,
        "duplicate names must be disambiguated"
    );
    assert_eq!(g6.label_source, DiscoveryLabelSource::InterfaceDescription);
    assert_eq!(g6.display_label, "USB-C Ethernet");
    assert_eq!(g7.label_source, DiscoveryLabelSource::Fallback);
    assert_eq!(g7.display_label, "Local network 1");

    // Rename group lan:1:7 locally in the inspector without any OS permission prompt or network ask.
    press(&mut rt, &view::graph_group_key("lan:1:7"));
    press(&mut rt, view::MAP_GROUP_RENAME_BTN_KEY);
    assert!(rt.find(view::MAP_GROUP_RENAME_INPUT_KEY).is_some());
    rt.update(|w, _| {
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .group_rename
            .as_mut()
            .unwrap()
            .input
            .text = "Bench switch".to_owned();
    });
    rt.frame(1.0 / 60.0);
    press(&mut rt, view::MAP_GROUP_RENAME_SAVE_KEY);

    let snap = rt.state.network_map.snapshot();
    let g7 = snap.discovery_group("lan:1:7").unwrap();
    assert_eq!(g7.display_label, "Bench switch");
    assert_eq!(g7.label_source, DiscoveryLabelSource::LocalLabel);
    assert!(
        asked(&mut replies).is_empty(),
        "local rename must not prompt or send network requests"
    );

    // Resetting the local label restores the automatic safe fallback.
    press(&mut rt, view::MAP_GROUP_RENAME_RESET_KEY);
    let snap = rt.state.network_map.snapshot();
    let g7 = snap.discovery_group("lan:1:7").unwrap();
    assert_eq!(g7.display_label, "Local network 1");
    assert_eq!(g7.label_source, DiscoveryLabelSource::Fallback);
}

#[test]
fn local_discovery_invalidates_on_expiry_denial_roam_wake_rejects_late_and_preserves_independent_group()
 {
    let studio = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let (mut rt, mut replies) = attach_with_pairings(vec![studio], Vec::new());
    press(&mut rt, NETWORK_MAP_BUTTON_KEY);
    let _ = asked(&mut replies);

    let initial = LocalDiscoverySnapshot {
        standing: LocalDiscoveryStanding::Active,
        browse_generation: 1,
        groups: vec![
            LocalDiscoveryInterfaceGroup {
                interface_index: 4,
                interface_name: "en0".to_owned(),
                interface_kind: LocalDiscoveryInterfaceKind::PhysicalEthernet,
                interface_description: Some("Ethernet".to_owned()),
                wifi_name: None,
                browse_generation: 1,
                continuity_generation: 1,
                freshest_age_ms: 2_000,
                associations: vec![LocalDiscoveryAssociation {
                    fingerprint: STUDIO_FP.to_owned(),
                    remote_name: "Studio".to_owned(),
                    age_ms: 2_000,
                    expires_in_ms: 58_000,
                }],
            },
            LocalDiscoveryInterfaceGroup {
                interface_index: 9,
                interface_name: "en1".to_owned(),
                interface_kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
                interface_description: Some("Wi-Fi".to_owned()),
                wifi_name: Some("Studio Wi-Fi".to_owned()),
                browse_generation: 1,
                continuity_generation: 1,
                freshest_age_ms: 3_000,
                associations: vec![LocalDiscoveryAssociation {
                    fingerprint: STUDIO_FP.to_owned(),
                    remote_name: "Studio".to_owned(),
                    age_ms: 3_000,
                    expires_in_ms: 57_000,
                }],
            },
        ],
        ..Default::default()
    };
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(2),
            Some(2),
            PassiveStandingUpdate::Loaded(standing_with_discovery(initial.clone())),
            Vec::new(),
        );
        w.set_network_map_group_label("lan:1:4".to_owned(), "Desk dock".to_owned());
        w.set_network_map_group_label("lan:1:9".to_owned(), "Lab Wi-Fi".to_owned());
    });
    rt.frame(1.0 / 60.0);

    // Select lan:1:4.
    press(&mut rt, &view::graph_group_key("lan:1:4"));

    // Late out-of-order loopback response (request_id 1 < 2) must be rejected.
    let late_empty = LocalDiscoverySnapshot {
        standing: LocalDiscoveryStanding::Active,
        browse_generation: 1,
        ..Default::default()
    };
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(1),
            Some(1),
            PassiveStandingUpdate::Loaded(standing_with_discovery(late_empty)),
            Vec::new(),
        );
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.network_map.snapshot().discovery_groups.len(), 2);

    // Expiry / interface removal of lan:1:4 while lan:1:9 survives independently:
    // lan:1:4 disappears and selection falls back cleanly; lan:1:9 and its local label survive.
    let only_wifi = LocalDiscoverySnapshot {
        standing: LocalDiscoveryStanding::Active,
        browse_generation: 1,
        groups: vec![initial.groups[1].clone()],
        ..Default::default()
    };
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(3),
            Some(3),
            PassiveStandingUpdate::Loaded(standing_with_discovery(only_wifi)),
            Vec::new(),
        );
    });
    rt.frame(1.0 / 60.0);
    let snap = rt.state.network_map.snapshot();
    assert_eq!(snap.discovery_groups.len(), 1);
    let surviving = snap.discovery_group("lan:1:9").unwrap();
    assert_eq!(surviving.display_label, "Lab Wi-Fi");
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        MapSelection::ThisMachine
    );
    assert!(rt.find(view::MAP_NOTICE_KEY).is_some());

    // Wake / roam bumps browse_generation to 2 with empty groups: clears surviving group & label.
    let after_wake = LocalDiscoverySnapshot {
        standing: LocalDiscoveryStanding::Active,
        browse_generation: 2,
        ..Default::default()
    };
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(4),
            Some(4),
            PassiveStandingUpdate::Loaded(standing_with_discovery(after_wake)),
            Vec::new(),
        );
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.network_map.snapshot().discovery_groups.is_empty());

    // Late observation from older browse_generation 1 is rejected even with higher request_id.
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(5),
            Some(5),
            PassiveStandingUpdate::Loaded(standing_with_discovery(initial)),
            Vec::new(),
        );
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.network_map.snapshot().discovery_groups.is_empty(),
        "older browse_generation must be rejected"
    );

    // Denial sets DeniedOrDisabled standing and renders honest denied notice without disturbing connections.
    let denied = LocalDiscoverySnapshot {
        standing: LocalDiscoveryStanding::DeniedOrDisabled,
        browse_generation: 3,
        ..Default::default()
    };
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(6),
            Some(6),
            PassiveStandingUpdate::Loaded(standing_with_discovery(denied)),
            Vec::new(),
        );
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find(view::MAP_DISCOVERY_DENIED_KEY).is_some());
    assert!(rt.state.network_map.snapshot().discovery_groups.is_empty());
}

#[test]
fn local_discovery_scenes_render_cleanly_on_mac_windows_and_linux() {
    for platform in [Platform::Mac, Platform::Windows, Platform::Linux] {
        for form in [Form::Light, Form::Dark] {
            let mut rt = Opening::new().os(form).open().rt;
            crate::testing::pose(&mut rt, "network-map-discovery");
            rt.update(|w, _| w.platform = platform);
            rt.frame(1.0 / 60.0);
            assert!(rt.find(view::MAP_DISCOVERY_GROUPS_KEY).is_some());
            assert!(rt.find(view::MAP_INSPECTOR_KEY).is_some());

            crate::testing::pose(&mut rt, "network-map-discovery-list");
            rt.update(|w, _| w.platform = platform);
            rt.frame(1.0 / 60.0);
            assert!(rt.find(view::MAP_LIST_DISCOVERY_KEY).is_some());

            crate::testing::pose(&mut rt, "network-map-discovery-inferred");
            rt.update(|w, _| w.platform = platform);
            rt.frame(1.0 / 60.0);
            assert!(rt.find(view::MAP_DISCOVERY_GROUPS_KEY).is_some());
            assert!(rt.find(view::MAP_INSPECTOR_KEY).is_some());

            crate::testing::pose(&mut rt, "network-map-discovery-inferred-list");
            rt.update(|w, _| w.platform = platform);
            rt.frame(1.0 / 60.0);
            assert!(rt.find(view::MAP_LIST_DISCOVERY_KEY).is_some());
        }
    }
}

#[test]
fn open_map_expires_local_discovery_groups_advances_age_and_refreshes_passively_only_while_open() {
    let studio = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let (mut rt, mut replies) = attach_with_pairings(vec![studio], Vec::new());

    press(&mut rt, NETWORK_MAP_BUTTON_KEY);
    let initial_asks = asked(&mut replies);
    assert_eq!(initial_asks.len(), 2);
    assert_only_passive_local_reads(&initial_asks);

    let short_ttl = LocalDiscoverySnapshot {
        standing: LocalDiscoveryStanding::Active,
        browse_generation: 1,
        groups: vec![LocalDiscoveryInterfaceGroup {
            interface_index: 4,
            interface_name: "en0".to_owned(),
            interface_kind: LocalDiscoveryInterfaceKind::PhysicalEthernet,
            interface_description: Some("Ethernet".to_owned()),
            wifi_name: None,
            browse_generation: 1,
            continuity_generation: 1,
            freshest_age_ms: 2_000,
            associations: vec![LocalDiscoveryAssociation {
                fingerprint: STUDIO_FP.to_owned(),
                remote_name: "Studio".to_owned(),
                age_ms: 2_000,
                expires_in_ms: 4_000,
            }],
        }],
        ..Default::default()
    };
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(1),
            Some(1),
            PassiveStandingUpdate::Loaded(standing_with_discovery(short_ttl.clone())),
            Vec::new(),
        );
        w.set_network_map_group_label("lan:1:4".to_owned(), "Desk switch".to_owned());
    });
    rt.frame(1.0 / 60.0);
    press(&mut rt, &view::graph_group_key("lan:1:4"));
    let _ = asked(&mut replies);

    // Advance 1.1s while the map stays open: displayed age advances (2s -> 3s) and
    // one passive loopback refresh is scheduled (still zero probes/dials/discovery).
    rt.frame(1.1);
    let strip_text = collect_all_text(&rt, view::MAP_DISCOVERY_GROUPS_KEY);
    assert!(
        strip_text.contains("3s ago"),
        "age should advance: {strip_text}"
    );
    let tick_asks = asked(&mut replies);
    assert_eq!(tick_asks.len(), 1);
    assert_only_passive_local_reads(&tick_asks);

    // Advance another 3.2s (past expires_in_ms = 4_000ms) with no new server reply:
    // expired group clears automatically, selection falls back with notice, and custom label is pruned.
    rt.frame(3.2);
    assert!(
        rt.state.network_map.snapshot().discovery_groups.is_empty(),
        "expired discovery group must clear while map stays open"
    );
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        MapSelection::ThisMachine
    );
    assert!(rt.find(view::MAP_NOTICE_KEY).is_some());
    let _ = asked(&mut replies);

    // If a fresh snapshot later arrives for the same interface, the pruned custom label must NOT return.
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(2),
            Some(2),
            PassiveStandingUpdate::Loaded(standing_with_discovery(short_ttl)),
            Vec::new(),
        );
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state
            .network_map
            .snapshot()
            .discovery_group("lan:1:4")
            .unwrap()
            .display_label,
        "Ethernet",
        "pruned custom label must not resurrect after expiry"
    );

    // Close the map and advance 2s: zero passive refreshes while map is closed.
    press(&mut rt, view::MAP_CLOSE_KEY);
    let _ = asked(&mut replies);
    rt.frame(2.0);
    assert!(
        asked(&mut replies).is_empty(),
        "closed network map must not schedule passive refreshes"
    );
}

#[test]
fn failed_passive_standing_refresh_withdraws_groups_while_connectivity_check_followup_preserves_them_and_is_not_dropped()
 {
    let studio = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let (mut rt, mut replies) = attach_with_pairings(vec![studio], Vec::new());
    press(&mut rt, NETWORK_MAP_BUTTON_KEY);
    let _ = asked(&mut replies);

    let discovery = LocalDiscoverySnapshot {
        standing: LocalDiscoveryStanding::Active,
        browse_generation: 2,
        groups: vec![LocalDiscoveryInterfaceGroup {
            interface_index: 4,
            interface_name: "en0".to_owned(),
            interface_kind: LocalDiscoveryInterfaceKind::PhysicalEthernet,
            interface_description: Some("Ethernet".to_owned()),
            wifi_name: None,
            browse_generation: 2,
            continuity_generation: 2,
            freshest_age_ms: 1_000,
            associations: vec![LocalDiscoveryAssociation {
                fingerprint: STUDIO_FP.to_owned(),
                remote_name: "Studio".to_owned(),
                age_ms: 1_000,
                expires_in_ms: 60_000,
            }],
        }],
        ..Default::default()
    };
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(2),
            Some(2),
            PassiveStandingUpdate::Loaded(standing_with_discovery(discovery)),
            Vec::new(),
        );
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.network_map.snapshot().discovery_groups.len(), 1);
    assert_eq!(
        rt.state
            .network_map
            .snapshot()
            .outgoing(STUDIO_FP, "Studio")
            .unwrap()
            .connectivity,
        OutgoingConnectivity::Idle
    );

    // An explicit connectivity check finishes AFTER map open (Unchanged standing, None request_id):
    // must NOT be dropped by request_id 2 AND must preserve existing local discovery groups.
    let checked_obs = RemoteConnectivitySnapshot {
        remote: "Studio".to_owned(),
        selected_work_path: Some(ServingPathKind::DirectQuic),
        connections: vec![ActiveConnectionDetail {
            path: ServingPathKind::DirectQuic,
            connections: 1,
            carrying_selected_work: true,
            this_device_carrier: None,
            remote_carrier: None,
        }],
        ..Default::default()
    };
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            None,
            None,
            PassiveStandingUpdate::Unchanged,
            vec![checked_obs],
        );
    });
    rt.frame(1.0 / 60.0);
    let snap = rt.state.network_map.snapshot();
    assert_eq!(
        snap.outgoing(STUDIO_FP, "Studio").unwrap().connectivity,
        OutgoingConnectivity::Connected {
            path_summary: "Direct · QUIC".to_owned(),
            is_relay: false,
        }
    );
    assert_eq!(
        snap.discovery_groups.len(),
        1,
        "connectivity-check followup must preserve existing discovery groups"
    );

    // A failed passive standing refresh immediately withdraws stale local discovery groups.
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(3),
            Some(3),
            PassiveStandingUpdate::Failed,
            Vec::new(),
        );
    });
    rt.frame(1.0 / 60.0);
    let snap = rt.state.network_map.snapshot();
    assert_eq!(snap.discovery_standing, LocalDiscoveryStanding::Unavailable);
    assert!(
        snap.discovery_groups.is_empty(),
        "failed passive refresh must withdraw stale discovery groups immediately"
    );
}

#[test]
fn single_interface_roam_drops_roamed_custom_label_while_surviving_interface_keeps_its_label() {
    let studio = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let (mut rt, mut replies) = attach_with_pairings(vec![studio], Vec::new());
    press(&mut rt, NETWORK_MAP_BUTTON_KEY);
    let _ = asked(&mut replies);

    let eth_group = LocalDiscoveryInterfaceGroup {
        interface_index: 4,
        interface_name: "en0".to_owned(),
        interface_kind: LocalDiscoveryInterfaceKind::PhysicalEthernet,
        interface_description: Some("Ethernet".to_owned()),
        wifi_name: None,
        browse_generation: 1,
        continuity_generation: 1,
        freshest_age_ms: 2_000,
        associations: vec![LocalDiscoveryAssociation {
            fingerprint: STUDIO_FP.to_owned(),
            remote_name: "Studio".to_owned(),
            age_ms: 2_000,
            expires_in_ms: 60_000,
        }],
    };
    let wifi_before = LocalDiscoveryInterfaceGroup {
        interface_index: 9,
        interface_name: "en1".to_owned(),
        interface_kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
        interface_description: Some("Wi-Fi".to_owned()),
        wifi_name: Some("Home Wi-Fi".to_owned()),
        browse_generation: 1,
        continuity_generation: 2,
        freshest_age_ms: 2_000,
        associations: vec![LocalDiscoveryAssociation {
            fingerprint: STUDIO_FP.to_owned(),
            remote_name: "Studio".to_owned(),
            age_ms: 2_000,
            expires_in_ms: 60_000,
        }],
    };
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(1),
            Some(1),
            PassiveStandingUpdate::Loaded(standing_with_discovery(LocalDiscoverySnapshot {
                standing: LocalDiscoveryStanding::Active,
                browse_generation: 1,
                groups: vec![eth_group.clone(), wifi_before],
                ..Default::default()
            })),
            Vec::new(),
        );
        w.set_network_map_group_label("lan:1:4".to_owned(), "Desk dock".to_owned());
        w.set_network_map_group_label("lan:2:9".to_owned(), "Home lounge".to_owned());
    });
    rt.frame(1.0 / 60.0);

    assert_eq!(
        rt.state
            .network_map
            .snapshot()
            .discovery_group("lan:1:4")
            .unwrap()
            .display_label,
        "Desk dock"
    );
    assert_eq!(
        rt.state
            .network_map
            .snapshot()
            .discovery_group("lan:2:9")
            .unwrap()
            .display_label,
        "Home lounge"
    );

    // Wi-Fi roams to a different network (same global browse_generation = 1 because Ethernet
    // survived unchanged, but Wi-Fi gets a fresh per-interface continuity_generation = 3).
    let wifi_after_roam = LocalDiscoveryInterfaceGroup {
        interface_index: 9,
        interface_name: "en1".to_owned(),
        interface_kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
        interface_description: Some("Wi-Fi".to_owned()),
        wifi_name: Some("Office Wi-Fi".to_owned()),
        browse_generation: 1,
        continuity_generation: 3,
        freshest_age_ms: 1_000,
        associations: vec![LocalDiscoveryAssociation {
            fingerprint: STUDIO_FP.to_owned(),
            remote_name: "Studio".to_owned(),
            age_ms: 1_000,
            expires_in_ms: 60_000,
        }],
    };
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(2),
            Some(2),
            PassiveStandingUpdate::Loaded(standing_with_discovery(LocalDiscoverySnapshot {
                standing: LocalDiscoveryStanding::Active,
                browse_generation: 1,
                groups: vec![eth_group, wifi_after_roam],
                ..Default::default()
            })),
            Vec::new(),
        );
    });
    rt.frame(1.0 / 60.0);

    let snap = rt.state.network_map.snapshot();
    assert_eq!(
        snap.discovery_group("lan:1:4").unwrap().display_label,
        "Desk dock",
        "unaffected surviving Ethernet must keep its custom local label"
    );
    assert!(
        snap.discovery_group("lan:2:9").is_none(),
        "old Wi-Fi continuity ID must be gone after roam"
    );
    let roamed_wifi = snap.discovery_group("lan:3:9").unwrap();
    assert_eq!(
        roamed_wifi.display_label, "Office Wi-Fi",
        "roamed Wi-Fi must drop the old custom label and use the new network's label"
    );
    assert_eq!(roamed_wifi.label_source, DiscoveryLabelSource::WifiName);
}
#[test]
fn inferred_ethernet_wifi_group_explains_evidence_in_graph_list_inspector_and_respects_platform_gate()
 {
    let studio = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let pocket = make_remote(
        "Pocket",
        POCKET_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let (mut rt, mut replies) = attach_with_pairings(vec![studio, pocket], Vec::new());
    press(&mut rt, NETWORK_MAP_BUTTON_KEY);
    let _ = asked(&mut replies);

    let relay_obs = RemoteConnectivitySnapshot {
        remote: "Studio".to_owned(),
        selected_work_path: Some(ServingPathKind::RelayQuic),
        connections: vec![ActiveConnectionDetail {
            path: ServingPathKind::RelayQuic,
            connections: 1,
            carrying_selected_work: true,
            this_device_carrier: None,
            remote_carrier: None,
        }],
        ..Default::default()
    };

    let base_groups = vec![
        LocalDiscoveryInterfaceGroup {
            interface_index: 4,
            interface_name: "en0".to_owned(),
            interface_kind: LocalDiscoveryInterfaceKind::PhysicalEthernet,
            interface_description: Some("Ethernet".to_owned()),
            wifi_name: None,
            browse_generation: 1,
            continuity_generation: 1,
            freshest_age_ms: 3_000,
            associations: vec![LocalDiscoveryAssociation {
                fingerprint: STUDIO_FP.to_owned(),
                remote_name: "Studio".to_owned(),
                age_ms: 3_000,
                expires_in_ms: 57_000,
            }],
        },
        LocalDiscoveryInterfaceGroup {
            interface_index: 9,
            interface_name: "en1".to_owned(),
            interface_kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
            interface_description: Some("Wi-Fi".to_owned()),
            wifi_name: Some("Studio Wi-Fi".to_owned()),
            browse_generation: 1,
            continuity_generation: 1,
            freshest_age_ms: 5_000,
            associations: vec![LocalDiscoveryAssociation {
                fingerprint: STUDIO_FP.to_owned(),
                remote_name: "Studio".to_owned(),
                age_ms: 5_000,
                expires_in_ms: 55_000,
            }],
        },
        LocalDiscoveryInterfaceGroup {
            interface_index: 14,
            interface_name: "eth0".to_owned(),
            interface_kind: LocalDiscoveryInterfaceKind::Wsl,
            interface_description: Some("WSL".to_owned()),
            wifi_name: None,
            browse_generation: 1,
            continuity_generation: 1,
            freshest_age_ms: 8_000,
            associations: vec![LocalDiscoveryAssociation {
                fingerprint: POCKET_FP.to_owned(),
                remote_name: "Pocket".to_owned(),
                age_ms: 8_000,
                expires_in_ms: 52_000,
            }],
        },
    ];
    let inferred_entry = LocalDiscoveryInferredGroup {
        interface_indices: vec![4, 9],
        corroboration: LocalDiscoveryCorroborationKind::GatewayLinkLayer,
        corroboration_age_ms: 6_000,
        corroboration_expires_in_ms: 54_000,
        shared_announcement_count: 1,
        continuity_generation: 1,
    };

    // 1. Platform gate not yet enabled (PendingHardwareVerification): groups stay separate and usable.
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(1),
            Some(1),
            PassiveStandingUpdate::Loaded(standing_with_discovery(LocalDiscoverySnapshot {
                standing: LocalDiscoveryStanding::Active,
                browse_generation: 1,
                correlation_support: LocalDiscoveryPlatformSupport::PendingHardwareVerification,
                groups: base_groups.clone(),
                inferred_groups: vec![inferred_entry.clone()],
            })),
            vec![relay_obs.clone()],
        );
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.network_map.snapshot().discovery_groups.len(), 3);
    assert!(
        rt.state
            .network_map
            .snapshot()
            .discovery_groups
            .iter()
            .all(|g| !g.is_inferred()),
        "merging must stay off when platform support is PendingHardwareVerification"
    );

    // 2. Platform gate enabled: Ethernet + Wi-Fi combine into one inferred group while WSL stays separate.
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(2),
            Some(2),
            PassiveStandingUpdate::Loaded(standing_with_discovery(LocalDiscoverySnapshot {
                standing: LocalDiscoveryStanding::Active,
                browse_generation: 1,
                correlation_support: LocalDiscoveryPlatformSupport::Enabled,
                groups: base_groups,
                inferred_groups: vec![inferred_entry],
            })),
            vec![relay_obs],
        );
    });
    rt.frame(1.0 / 60.0);

    let snap = rt.state.network_map.snapshot();
    assert_eq!(snap.discovery_groups.len(), 2);
    let inferred = snap
        .discovery_group("lan-inferred:1:4:9")
        .expect("inferred group present");
    assert!(inferred.is_inferred());
    assert_eq!(inferred.display_label, "Studio Wi-Fi");
    assert_eq!(inferred.members.len(), 1);
    assert_eq!(inferred.members[0].fingerprint, STUDIO_FP);

    // Studio remains one machine node with its active Shaman relay path untouched.
    let studio_node = snap.machine(STUDIO_FP).unwrap();
    assert_eq!(studio_node.discovery_associations.len(), 1);
    assert!(studio_node.discovery_associations[0].is_inferred);
    assert_eq!(
        studio_node.outgoing[0].connectivity,
        OutgoingConnectivity::Connected {
            path_summary: "Relay · QUIC".to_owned(),
            is_relay: true,
        }
    );

    // Graph strip marks the group as inferred using safe kinds (raw interface names stay hidden);
    // inspector explains all three tests and uncertainty.
    let strip_text = collect_all_text(&rt, view::MAP_DISCOVERY_GROUPS_KEY);
    assert!(
        strip_text.contains("Inferred (Ethernet + Wi-Fi)"),
        "strip: {strip_text}"
    );
    assert!(
        !strip_text.contains("en0") && !strip_text.contains("en1"),
        "raw interface names must stay hidden in discovery strip before reveal: {strip_text}"
    );
    press(&mut rt, &view::graph_group_key("lan-inferred:1:4:9"));
    let inspector_text = collect_all_text(&rt, view::MAP_INSPECTOR_KEY);
    assert!(
        inspector_text.contains("Inferred group (reversible pairwise correlation)"),
        "inspector: {inspector_text}"
    );
    assert!(
        inspector_text
            .contains("matching current announcement (same rotating instance, address, and ports)"),
        "inspector: {inspector_text}"
    );
    assert!(
        inspector_text.contains("Fresh, unambiguous gateway IP and link-layer address"),
        "inspector: {inspector_text}"
    );
    assert!(
        inspector_text
            .contains("Splits automatically on contradiction, expiry, or missing support"),
        "inspector: {inspector_text}"
    );
    assert!(
        inspector_text.contains("Relay · QUIC"),
        "active Shaman relay path must stay visible: {inspector_text}"
    );

    // List view also explains the inferred group and keeps WSL separate.
    rt.update(|w, _| {
        let snap = w.network_map.snapshot().clone();
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .set_presentation(MapPresentation::List, &snap);
    });
    rt.frame(1.0 / 60.0);
    let list_text = collect_all_text(&rt, view::MAP_LIST_KEY);
    assert!(list_text.contains("Inferred group"), "list: {list_text}");
    assert!(list_text.contains("WSL"), "list: {list_text}");
    assert!(
        asked(&mut replies).is_empty(),
        "inspecting inferred groups must remain strictly passive"
    );
}

#[test]
fn inferred_group_splits_on_expiry_contradiction_and_roam_preserving_selection_and_preventing_unsafe_label_reuse()
 {
    let studio = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let (mut rt, mut replies) = attach_with_pairings(vec![studio], Vec::new());
    press(&mut rt, NETWORK_MAP_BUTTON_KEY);
    let _ = asked(&mut replies);

    let eth = LocalDiscoveryInterfaceGroup {
        interface_index: 4,
        interface_name: "en0".to_owned(),
        interface_kind: LocalDiscoveryInterfaceKind::PhysicalEthernet,
        interface_description: Some("Ethernet".to_owned()),
        wifi_name: None,
        browse_generation: 1,
        continuity_generation: 1,
        freshest_age_ms: 2_000,
        associations: vec![LocalDiscoveryAssociation {
            fingerprint: STUDIO_FP.to_owned(),
            remote_name: "Studio".to_owned(),
            age_ms: 2_000,
            expires_in_ms: 60_000,
        }],
    };
    let wifi = LocalDiscoveryInterfaceGroup {
        interface_index: 9,
        interface_name: "en1".to_owned(),
        interface_kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
        interface_description: Some("Wi-Fi".to_owned()),
        wifi_name: Some("Office".to_owned()),
        browse_generation: 1,
        continuity_generation: 1,
        freshest_age_ms: 2_000,
        associations: vec![LocalDiscoveryAssociation {
            fingerprint: STUDIO_FP.to_owned(),
            remote_name: "Studio".to_owned(),
            age_ms: 2_000,
            expires_in_ms: 60_000,
        }],
    };
    // Conflicting name on an unmerged separate interface: must disambiguate, never merge by name.
    let conflicting_name_iface = LocalDiscoveryInterfaceGroup {
        interface_index: 12,
        interface_name: "en2".to_owned(),
        interface_kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
        interface_description: Some("USB Wi-Fi".to_owned()),
        wifi_name: Some("Office".to_owned()),
        browse_generation: 1,
        continuity_generation: 1,
        freshest_age_ms: 3_000,
        associations: vec![LocalDiscoveryAssociation {
            fingerprint: STUDIO_FP.to_owned(),
            remote_name: "Studio".to_owned(),
            age_ms: 3_000,
            expires_in_ms: 60_000,
        }],
    };

    // Start with inferred group (4 + 9) plus separate conflicting-name group (12).
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(1),
            Some(1),
            PassiveStandingUpdate::Loaded(standing_with_discovery(LocalDiscoverySnapshot {
                standing: LocalDiscoveryStanding::Active,
                browse_generation: 1,
                correlation_support: LocalDiscoveryPlatformSupport::Enabled,
                groups: vec![eth.clone(), wifi.clone(), conflicting_name_iface.clone()],
                inferred_groups: vec![LocalDiscoveryInferredGroup {
                    interface_indices: vec![4, 9],
                    corroboration: LocalDiscoveryCorroborationKind::IdentifiedNetwork,
                    corroboration_age_ms: 1_000,
                    corroboration_expires_in_ms: 3_000,
                    shared_announcement_count: 1,
                    continuity_generation: 1,
                }],
            })),
            Vec::new(),
        );
    });
    rt.frame(1.0 / 60.0);

    // Conflicting "Office" names stay separate and are disambiguated without leaking raw OS names.
    let snap = rt.state.network_map.snapshot();
    assert_eq!(snap.discovery_groups.len(), 2);
    let inferred = snap.discovery_group("lan-inferred:1:4:9").unwrap();
    assert!(inferred.has_duplicate_label);
    assert!(inferred.display_label.contains("Ethernet + Wi-Fi"));
    assert!(!inferred.display_label.contains("en0"));
    let separate = snap.discovery_group("lan:1:12").unwrap();
    assert!(separate.has_duplicate_label);
    assert!(separate.display_label.contains("Wi-Fi"));
    assert!(!separate.display_label.contains("en2"));

    // Select the inferred group and give it a local custom label.
    press(&mut rt, &view::graph_group_key("lan-inferred:1:4:9"));
    rt.update(|w, _| {
        w.set_network_map_group_label(
            "lan-inferred:1:4:9".to_owned(),
            "Main studio desk".to_owned(),
        );
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state
            .network_map
            .snapshot()
            .discovery_group("lan-inferred:1:4:9")
            .unwrap()
            .display_label,
        "Main studio desk"
    );

    // Advance clock past corroboration_expires_in_ms (3_000ms) while map stays open:
    // inferred group splits immediately into separate Ethernet + Wi-Fi groups, selection
    // transitions cleanly to a surviving constituent group with a notice, and the custom
    // label is dropped (never silently applied to split groups).
    rt.frame(3.5);
    let snap = rt.state.network_map.snapshot();
    assert_eq!(snap.discovery_groups.len(), 3);
    assert!(snap.discovery_group("lan-inferred:1:4:9").is_none());
    assert_eq!(
        snap.discovery_group("lan:1:4").unwrap().display_label,
        "Ethernet"
    );
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        MapSelection::DiscoveryGroup {
            group_id: "lan:1:4".to_owned()
        }
    );
    assert!(rt.find(view::MAP_NOTICE_KEY).is_some());

    // Now select the Studio machine identity and verify it survives merge, split, and roam
    // without losing machine selection.
    rt.update(|w, _| {
        let snap = w.network_map.snapshot().clone();
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .select(
                MapSelection::Machine {
                    fingerprint: STUDIO_FP.to_owned(),
                    alias: Some("Studio".to_owned()),
                },
                &snap,
            );
    });
    rt.frame(1.0 / 60.0);

    // Re-correlate with a new continuity generation (2): previous custom label must NOT return,
    // and Studio machine selection stays intact.
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(2),
            Some(2),
            PassiveStandingUpdate::Loaded(standing_with_discovery(LocalDiscoverySnapshot {
                standing: LocalDiscoveryStanding::Active,
                browse_generation: 1,
                correlation_support: LocalDiscoveryPlatformSupport::Enabled,
                groups: vec![eth, wifi],
                inferred_groups: vec![LocalDiscoveryInferredGroup {
                    interface_indices: vec![4, 9],
                    corroboration: LocalDiscoveryCorroborationKind::IdentifiedNetwork,
                    corroboration_age_ms: 500,
                    corroboration_expires_in_ms: 30_000,
                    shared_announcement_count: 1,
                    continuity_generation: 2,
                }],
            })),
            Vec::new(),
        );
    });
    rt.frame(1.0 / 60.0);
    let reformed = rt
        .state
        .network_map
        .snapshot()
        .discovery_group("lan-inferred:2:4:9")
        .unwrap();
    assert_eq!(
        reformed.display_label, "Office",
        "custom label from before split must never silently return after break in continuity"
    );
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        MapSelection::Machine {
            fingerprint: STUDIO_FP.to_owned(),
            alias: Some("Studio".to_owned()),
        }
    );

    // Full roam / restart (browse_generation = 2, empty discovery): Studio identity & selection remain intact.
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(3),
            Some(3),
            PassiveStandingUpdate::Loaded(standing_with_discovery(LocalDiscoverySnapshot {
                standing: LocalDiscoveryStanding::Active,
                browse_generation: 2,
                correlation_support: LocalDiscoveryPlatformSupport::Enabled,
                ..Default::default()
            })),
            Vec::new(),
        );
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.network_map.snapshot().discovery_groups.is_empty());
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        MapSelection::Machine {
            fingerprint: STUDIO_FP.to_owned(),
            alias: Some("Studio".to_owned()),
        }
    );
}

#[test]
fn live_connections_render_concurrent_same_kind_draining_quiet_subs_and_missing_evidence() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "network-map-connections");
    rt.frame(1.0 / 60.0);

    // 1. Graph has 8 distinct selectable edges (4 direct/unknown outgoing + 2 relay leg edges for
    //    conn-out-1's ready Relay · QUIC backup + 2 relay leg edges for incoming Relay · QUIC
    //    conn-in-1 routed through Shaman relay) for Studio.
    let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
    assert_eq!(map.graph.edges().len(), 8);
    assert!(
        super::model::NetworkMapWindow::selection_from_edge_id(
            &format!("conn:out:{STUDIO_FP}:Studio:conn-out-1"),
            rt.state.network_map.snapshot(),
        )
        .is_some()
    );
    assert!(
        super::model::NetworkMapWindow::selection_from_edge_id(
            &format!("conn-leg:local:in:{STUDIO_FP}:{STUDIO_FP}:conn-in-1"),
            rt.state.network_map.snapshot(),
        )
        .is_some()
    );
    assert!(
        super::model::NetworkMapWindow::selection_from_edge_id(
            &format!("conn-leg:far:in:{STUDIO_FP}:{STUDIO_FP}:conn-in-1"),
            rt.state.network_map.snapshot(),
        )
        .is_some()
    );

    // 2. Pose the named connection-inspector scene in List presentation: every live connection has
    //    its own selectable row and conn-out-1 is selected in the inspector.
    crate::testing::pose(&mut rt, "network-map-connection-inspector");
    rt.frame(1.0 / 60.0);
    for id in [
        "conn-out-1",
        "conn-out-2",
        "conn-out-3",
        "conn-out-4",
        "conn-in-1",
    ] {
        assert!(
            rt.find(&view::list_connection_key(id)).is_some(),
            "list must render individual row for {id}"
        );
    }
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        MapSelection::Connection {
            fingerprint: STUDIO_FP.to_owned(),
            direction: ConnectionDirection::Outgoing,
            pairing_key: "Studio".to_owned(),
            connection_id: "conn-out-1".to_owned(),
        }
    );

    // 3. Stale revision (9 < 10) must be rejected without clobbering revision 10.
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 9,
            connections: Vec::new(),
            remotes: Vec::new(),
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    assert_eq!(rt.state.network_map.snapshot().live_connection_count(), 5);

    // 4. Newer revision (11) where conn-out-1 closes -> keeps conn-out-1 selected as ended
    //    so the inspector shows "Connection ended" rather than silently losing traceability (#1279).
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 11,
            connections: Vec::new(),
            remotes: Vec::new(),
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
    assert_eq!(
        map.selection,
        MapSelection::Connection {
            fingerprint: STUDIO_FP.to_owned(),
            direction: ConnectionDirection::Outgoing,
            pairing_key: "Studio".to_owned(),
            connection_id: "conn-out-1".to_owned(),
        }
    );
    assert!(map.ended_connection.is_some());
    assert_eq!(map.notice.as_deref(), Some("Connection ended."));
    assert_eq!(
        element(&rt, "network-map-connection-ended-status")
            .text
            .as_deref(),
        Some("Connection ended")
    );
}

#[test]
fn loopback_stream_drop_withdraws_live_claims_and_accepts_fresh_snapshot_after_reconnect() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "network-map-connection-inspector");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.network_map.snapshot().live_connection_count(), 5);

    // Stream drops/errors -> live connection claims are withdrawn immediately and outgoing
    // connectivity reverts to Unknown (not yet observed) rather than leaving stale connections live.
    rt.update(|w, _| {
        w.land_local_connectivity_stream_lost();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.network_map.snapshot().live_connection_count(), 0);
    assert_eq!(
        rt.state
            .network_map
            .snapshot()
            .outgoing(STUDIO_FP, "Studio")
            .unwrap()
            .connectivity,
        OutgoingConnectivity::Unknown
    );
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        MapSelection::Outgoing {
            fingerprint: STUDIO_FP.to_owned(),
            alias: "Studio".to_owned(),
        }
    );

    // After reconnect to a restarted server (new server_epoch 2 != 1, revision 1),
    // the fresh snapshot is accepted cleanly and restores live connections.
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 2,
            revision: 1,
            connections: vec![LiveConnectionRecord {
                connection_id: "conn-out-fresh".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance::new(
                    "path-out-fresh",
                    ServingPathKind::DirectQuic,
                )),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::Idle,
                subscriptions: Vec::new(),
                missing_evidence: Vec::new(),
            }],
            remotes: Vec::new(),
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.network_map.snapshot().live_connection_count(), 1);
    assert_eq!(
        rt.state
            .network_map
            .snapshot()
            .outgoing(STUDIO_FP, "Studio")
            .unwrap()
            .connectivity,
        OutgoingConnectivity::Connected {
            path_summary: "Direct · QUIC".to_owned(),
            is_relay: false,
        }
    );
}

#[test]
fn handoff_promotes_a_atomically_keeps_selection_labels_relay_legs_and_links_replacement_c_separately()
 {
    let mut rt = Opening::new().open().rt;
    // Start from the handoff scene's pairing setup, then drive the full sequence:
    // 1. A (Direct QUIC + validated Relay QUIC UDP backup) and B (Direct QUIC, No backup),
    //    reverse Studio -> Mac idle.
    crate::testing::pose(&mut rt, "network-map-handoff");
    rt.frame(1.0 / 60.0);

    let initial_studio_pos = rt
        .state
        .network_map
        .window(&MapTarget::InPlace)
        .unwrap()
        .graph
        .world_position(&rune_kit::GraphNodeId::from(STUDIO_FP))
        .expect("Studio node positioned");

    // Step 1: Before promotion, A is Direct QUIC with validated Relay QUIC (UDP) backup.
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 25,
            connections: vec![
                LiveConnectionRecord {
                    connection_id: "conn-out-A".to_owned(),
                    correlation_id: None,
                    direction: ConnectionDirection::Outgoing,
                    peer_fingerprint: STUDIO_FP.to_owned(),
                    remote_alias: Some("Studio".to_owned()),
                    peer_id: None,
                    primary: Some(PathInstance::new(
                        "path-out-A-r1",
                        ServingPathKind::DirectQuic,
                    )),
                    backups: vec![BackupPathObservation {
                        path_id: "path-out-A-r2".to_owned(),
                        kind: ServingPathKind::RelayQuic,
                        this_device_carrier: Some(RelayLegCarrier::Udp),
                        remote_carrier: None,
                        state: BackupPathState::Ready,
                        last_validation_age_ms: None,
                        latency: shaman_protocol::PathLatencyReading::AwaitingMeasurement,
                    }],
                    backup_evidence: BackupEvidence::Complete,
                    work_state: ConnectionWorkState::CarryingWork,
                    subscriptions: vec![BoundSubscription {
                        subscription_id: "sub-out-A".to_owned(),
                        kind: SubscriptionKind::SessionEvents,
                        session_id: Some("sess-handoff".to_owned()),
                    }],
                    missing_evidence: Vec::new(),
                },
                LiveConnectionRecord {
                    connection_id: "conn-out-B".to_owned(),
                    correlation_id: None,
                    direction: ConnectionDirection::Outgoing,
                    peer_fingerprint: STUDIO_FP.to_owned(),
                    remote_alias: Some("Studio".to_owned()),
                    peer_id: None,
                    primary: Some(PathInstance::new(
                        "path-out-B-r1",
                        ServingPathKind::DirectQuic,
                    )),
                    backups: Vec::new(),
                    backup_evidence: BackupEvidence::Complete,
                    work_state: ConnectionWorkState::CarryingWork,
                    subscriptions: vec![BoundSubscription {
                        subscription_id: "sub-out-B".to_owned(),
                        kind: SubscriptionKind::SessionEvents,
                        session_id: Some("sess-direct".to_owned()),
                    }],
                    missing_evidence: Vec::new(),
                },
            ],
            remotes: Vec::new(),
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);

    // Graph has relay backup edges for A carrying A's connection_id on BOTH legs, and clicking
    // either leg resolves to A.
    {
        let snap = rt.state.network_map.snapshot();
        let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
        let local_backup_id =
            format!("backup-leg:local:out:{STUDIO_FP}:Studio:conn-out-A:path-out-A-r2");
        let far_backup_id =
            format!("backup-leg:far:out:{STUDIO_FP}:Studio:conn-out-A:path-out-A-r2");
        assert_eq!(
            NetworkMapWindow::selection_from_edge_id(&local_backup_id, snap),
            Some(MapSelection::Connection {
                fingerprint: STUDIO_FP.to_owned(),
                direction: ConnectionDirection::Outgoing,
                pairing_key: "Studio".to_owned(),
                connection_id: "conn-out-A".to_owned(),
            })
        );
        assert_eq!(
            NetworkMapWindow::selection_from_edge_id(&far_backup_id, snap),
            Some(MapSelection::Connection {
                fingerprint: STUDIO_FP.to_owned(),
                direction: ConnectionDirection::Outgoing,
                pairing_key: "Studio".to_owned(),
                connection_id: "conn-out-A".to_owned(),
            })
        );
        assert!(
            map.graph
                .world_position(&rune_kit::GraphNodeId::from(
                    crate::network_map::model::RELAY_NODE_ID
                ))
                .is_some()
        );
    }

    // Step 2: Promote A's relay backup atomically in revision 26 (B stays Direct QUIC,
    // reverse Studio -> Mac stays idle, old direct primary NOT ready yet).
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 26,
            connections: vec![
                LiveConnectionRecord {
                    connection_id: "conn-out-A".to_owned(),
                    correlation_id: None,
                    direction: ConnectionDirection::Outgoing,
                    peer_fingerprint: STUDIO_FP.to_owned(),
                    remote_alias: Some("Studio".to_owned()),
                    peer_id: None,
                    primary: Some(PathInstance {
                        path_id: "path-out-A-r2".to_owned(),
                        kind: ServingPathKind::RelayQuic,
                        this_device_carrier: Some(RelayLegCarrier::Udp),
                        remote_carrier: None,
                        last_response_age_ms: None,
                        latency: shaman_protocol::PathLatencyReading::AwaitingMeasurement,
                        loss: shaman_protocol::PathLossReading::Unavailable,
                        traffic_counters: None,
                        tailscale_match: None,
                    }),
                    backups: Vec::new(),
                    backup_evidence: BackupEvidence::Complete,
                    work_state: ConnectionWorkState::CarryingWork,
                    subscriptions: vec![BoundSubscription {
                        subscription_id: "sub-out-A".to_owned(),
                        kind: SubscriptionKind::SessionEvents,
                        session_id: Some("sess-handoff".to_owned()),
                    }],
                    missing_evidence: vec![MissingConnectionEvidence::RemoteRelayCarrier],
                },
                LiveConnectionRecord {
                    connection_id: "conn-out-B".to_owned(),
                    correlation_id: None,
                    direction: ConnectionDirection::Outgoing,
                    peer_fingerprint: STUDIO_FP.to_owned(),
                    remote_alias: Some("Studio".to_owned()),
                    peer_id: None,
                    primary: Some(PathInstance::new(
                        "path-out-B-r1",
                        ServingPathKind::DirectQuic,
                    )),
                    backups: Vec::new(),
                    backup_evidence: BackupEvidence::Complete,
                    work_state: ConnectionWorkState::CarryingWork,
                    subscriptions: vec![BoundSubscription {
                        subscription_id: "sub-out-B".to_owned(),
                        kind: SubscriptionKind::SessionEvents,
                        session_id: Some("sess-direct".to_owned()),
                    }],
                    missing_evidence: Vec::new(),
                },
            ],
            remotes: Vec::new(),
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);

    // A stays selected, Studio's node position stays stable, B stays direct, reverse stays idle.
    let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
    assert_eq!(
        map.selection,
        MapSelection::Connection {
            fingerprint: STUDIO_FP.to_owned(),
            direction: ConnectionDirection::Outgoing,
            pairing_key: "Studio".to_owned(),
            connection_id: "conn-out-A".to_owned(),
        }
    );
    assert_eq!(
        map.graph
            .world_position(&rune_kit::GraphNodeId::from(STUDIO_FP)),
        Some(initial_studio_pos),
        "machine node position must stay stable across handoff"
    );
    let snap = rt.state.network_map.snapshot();
    assert!(
        snap.incoming(STUDIO_FP, STUDIO_FP)
            .unwrap()
            .connectivity
            .is_idle(),
        "reverse pairing must remain idle"
    );
    let conn_b = snap
        .connection(
            STUDIO_FP,
            ConnectionDirection::Outgoing,
            "Studio",
            "conn-out-B",
        )
        .unwrap();
    assert_eq!(
        conn_b.primary.as_ref().unwrap().kind,
        ServingPathKind::DirectQuic
    );

    // Inspector shows both relay legs with A's connection_id, far leg Unknown, and No backup.
    let inspector_text = collect_all_text(&rt, MAP_INSPECTOR_KEY);
    assert!(
        inspector_text.contains("conn-out-A · Local leg: UDP"),
        "{inspector_text}"
    );
    assert!(
        inspector_text.contains("conn-out-A · Far leg: Unknown"),
        "{inspector_text}"
    );
    assert!(inspector_text.contains("No backup"), "{inspector_text}");

    // Step 3: Change local relay leg carrier UDP -> WebSocket on the same path_id (revision 27).
    let conn_b_cloned = conn_b.clone();
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 27,
            connections: vec![
                LiveConnectionRecord {
                    connection_id: "conn-out-A".to_owned(),
                    correlation_id: None,
                    direction: ConnectionDirection::Outgoing,
                    peer_fingerprint: STUDIO_FP.to_owned(),
                    remote_alias: Some("Studio".to_owned()),
                    peer_id: None,
                    primary: Some(PathInstance {
                        path_id: "path-out-A-r2".to_owned(),
                        kind: ServingPathKind::RelayQuic,
                        this_device_carrier: Some(RelayLegCarrier::WebSocket),
                        remote_carrier: None,
                        last_response_age_ms: None,
                        latency: shaman_protocol::PathLatencyReading::AwaitingMeasurement,
                        loss: shaman_protocol::PathLossReading::Unavailable,
                        traffic_counters: None,
                        tailscale_match: None,
                    }),
                    backups: Vec::new(),
                    backup_evidence: BackupEvidence::Complete,
                    work_state: ConnectionWorkState::CarryingWork,
                    subscriptions: vec![BoundSubscription {
                        subscription_id: "sub-out-A".to_owned(),
                        kind: SubscriptionKind::SessionEvents,
                        session_id: Some("sess-handoff".to_owned()),
                    }],
                    missing_evidence: vec![MissingConnectionEvidence::RemoteRelayCarrier],
                },
                conn_b_cloned,
            ],
            remotes: Vec::new(),
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    let inspector_after_carrier = collect_all_text(&rt, MAP_INSPECTOR_KEY);
    assert!(
        inspector_after_carrier.contains("conn-out-A · Local leg: WebSocket"),
        "{inspector_after_carrier}"
    );
    assert!(
        inspector_after_carrier.contains("conn-out-A · Far leg: Unknown"),
        "{inspector_after_carrier}"
    );
    assert!(
        inspector_after_carrier.contains("path-out-A-r2"),
        "same path_id preserved across local carrier change: {inspector_after_carrier}"
    );

    // Delayed update (revision 26 < 27) MUST be rejected and must not revert WebSocket back to UDP.
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 26,
            connections: vec![LiveConnectionRecord {
                connection_id: "conn-out-A".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance {
                    path_id: "path-out-A-r2".to_owned(),
                    kind: ServingPathKind::RelayQuic,
                    this_device_carrier: Some(RelayLegCarrier::Udp),
                    remote_carrier: None,
                    last_response_age_ms: None,
                    latency: shaman_protocol::PathLatencyReading::AwaitingMeasurement,
                    loss: shaman_protocol::PathLossReading::Unavailable,
                    traffic_counters: None,
                    tailscale_match: None,
                }),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: Vec::new(),
                missing_evidence: Vec::new(),
            }],
            remotes: Vec::new(),
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(
        collect_all_text(&rt, MAP_INSPECTOR_KEY).contains("conn-out-A · Local leg: WebSocket"),
        "delayed update must be rejected"
    );

    // Step 4: Fresh HTTP/2 replacement C opens while A transitions to Draining (revision 28).
    // Both A (Draining, still selected, keeping its surviving subscription) and C (Direct · TCP,
    // distinct opaque connection_id and path_id, No backup) appear simultaneously.
    let conn_b_for_drain = rt
        .state
        .network_map
        .snapshot()
        .connection(
            STUDIO_FP,
            ConnectionDirection::Outgoing,
            "Studio",
            "conn-out-B",
        )
        .unwrap()
        .clone();
    let conn_c = LiveConnectionRecord {
        connection_id: "conn-out-C".to_owned(),
        correlation_id: None,
        direction: ConnectionDirection::Outgoing,
        peer_fingerprint: STUDIO_FP.to_owned(),
        remote_alias: Some("Studio".to_owned()),
        peer_id: None,
        primary: Some(PathInstance::new(
            "path-out-C-h2",
            ServingPathKind::DirectTcp,
        )),
        backups: Vec::new(),
        backup_evidence: BackupEvidence::Complete,
        work_state: ConnectionWorkState::CarryingWork,
        subscriptions: vec![BoundSubscription {
            subscription_id: "sub-out-C".to_owned(),
            kind: SubscriptionKind::SessionEvents,
            session_id: Some("sess-handoff".to_owned()),
        }],
        missing_evidence: Vec::new(),
    };
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 28,
            connections: vec![
                LiveConnectionRecord {
                    connection_id: "conn-out-A".to_owned(),
                    correlation_id: None,
                    direction: ConnectionDirection::Outgoing,
                    peer_fingerprint: STUDIO_FP.to_owned(),
                    remote_alias: Some("Studio".to_owned()),
                    peer_id: None,
                    primary: Some(PathInstance {
                        path_id: "path-out-A-r2".to_owned(),
                        kind: ServingPathKind::RelayQuic,
                        this_device_carrier: Some(RelayLegCarrier::WebSocket),
                        remote_carrier: None,
                        last_response_age_ms: None,
                        latency: shaman_protocol::PathLatencyReading::AwaitingMeasurement,
                        loss: shaman_protocol::PathLossReading::Unavailable,
                        traffic_counters: None,
                        tailscale_match: None,
                    }),
                    backups: Vec::new(),
                    backup_evidence: BackupEvidence::Complete,
                    work_state: ConnectionWorkState::Draining,
                    subscriptions: vec![BoundSubscription {
                        subscription_id: "sub-out-A".to_owned(),
                        kind: SubscriptionKind::SessionEvents,
                        session_id: Some("sess-handoff".to_owned()),
                    }],
                    missing_evidence: vec![MissingConnectionEvidence::RemoteRelayCarrier],
                },
                conn_b_for_drain.clone(),
                conn_c.clone(),
            ],
            remotes: Vec::new(),
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    {
        let snap = rt.state.network_map.snapshot();
        assert_eq!(snap.live_connection_count(), 3);
        let draining_a = snap
            .connection(
                STUDIO_FP,
                ConnectionDirection::Outgoing,
                "Studio",
                "conn-out-A",
            )
            .expect("draining A still live beside C");
        assert_eq!(draining_a.work_state, ConnectionWorkState::Draining);
        let live_c = snap
            .connection(
                STUDIO_FP,
                ConnectionDirection::Outgoing,
                "Studio",
                "conn-out-C",
            )
            .expect("fresh HTTP/2 replacement C live beside draining A");
        assert_eq!(
            live_c.primary.as_ref().unwrap().kind,
            ServingPathKind::DirectTcp
        );
        assert!(live_c.has_complete_no_backup());
        let draining_inspector = collect_all_text(&rt, MAP_INSPECTOR_KEY);
        assert!(
            draining_inspector.contains("Draining"),
            "selected A must show Draining beside C: {draining_inspector}"
        );
    }

    // Step 5: A actually closes (revision 29) -> A stays selected showing "Connection ended"
    // with fresh HTTP/2 replacement C linked separately.
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 29,
            connections: vec![conn_b_for_drain, conn_c],
            remotes: Vec::new(),
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        element(&rt, "network-map-connection-ended-status")
            .text
            .as_deref(),
        Some("Connection ended")
    );
    let ended_inspector = collect_all_text(&rt, MAP_INSPECTOR_KEY);
    assert!(ended_inspector.contains("conn-out-A"), "{ended_inspector}");
    assert!(ended_inspector.contains("conn-out-C"), "{ended_inspector}");

    // Clicking replacement C in A's ended inspector selects C separately.
    press(&mut rt, &view::inspector_connection_key("conn-out-C"));
    rt.frame(1.0 / 60.0);
    let map_after_c = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
    assert_eq!(
        map_after_c.selection,
        MapSelection::Connection {
            fingerprint: STUDIO_FP.to_owned(),
            direction: ConnectionDirection::Outgoing,
            pairing_key: "Studio".to_owned(),
            connection_id: "conn-out-C".to_owned(),
        }
    );
    assert!(map_after_c.ended_connection.is_none());

    // Also verify the named `network-map-connection-ended` scene poses cleanly on its own.
    crate::testing::pose(&mut rt, "network-map-connection-ended");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        element(&rt, "network-map-connection-ended-status")
            .text
            .as_deref(),
        Some("Connection ended")
    );
}

#[test]
fn aggregate_only_backup_is_shown_once_at_pairing_and_incomplete_connections_never_say_no_backup() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "network-map-aggregate-backup");
    rt.frame(1.0 / 60.0);

    let snap = rt.state.network_map.snapshot();
    let out = snap.outgoing(STUDIO_FP, "Studio").unwrap();
    assert_eq!(out.aggregate_backup, Some(ServingPathKind::RelayQuic));

    // Aggregate backup appears once at the pairing level in the list and inspector.
    let agg_key = format!("network-map-list-aggregate-backup-{STUDIO_FP}-Studio");
    let agg_el = element(&rt, &agg_key);
    assert!(
        agg_el
            .text
            .as_deref()
            .is_some_and(|t| t.contains("Relay · QUIC") && t.contains("ownership unknown"))
    );
    let inspector_text = collect_all_text(&rt, MAP_INSPECTOR_KEY);
    assert!(
        inspector_text.contains("Aggregate backup")
            && inspector_text.contains("Relay · QUIC · ownership unknown"),
        "{inspector_text}"
    );

    // Individual connections with incomplete backup evidence say "Backup unknown", NEVER "No backup".
    let row_a = element(&rt, &view::list_connection_key("conn-out-A"));
    let row_b = element(&rt, &view::list_connection_key("conn-out-B"));
    assert!(row_a.label.as_deref().unwrap().contains("Backup unknown"));
    assert!(!row_a.label.as_deref().unwrap().contains("No backup"));
    assert!(row_b.label.as_deref().unwrap().contains("Backup unknown"));
    assert!(!row_b.label.as_deref().unwrap().contains("No backup"));

    // Selecting connection A shows "Backup unknown" in the inspector, never "No backup".
    press(&mut rt, &view::list_connection_key("conn-out-A"));
    rt.frame(1.0 / 60.0);
    let conn_inspector = collect_all_text(&rt, MAP_INSPECTOR_KEY);
    assert!(
        conn_inspector.contains("Backup unknown"),
        "{conn_inspector}"
    );
    assert!(!conn_inspector.contains("No backup"), "{conn_inspector}");
}

#[test]
fn primary_and_backup_ages_tick_independently_and_heartbeats_never_refresh_them() {
    let mut opening = Opening::new().open();
    let rt = &mut opening.rt;
    let mut replies = running(rt);
    crate::testing::pose(rt, "network-map-connection-inspector");
    rt.frame(1.0 / 60.0);
    let _ = asked(&mut replies);

    // Initial rendered ages from scene: primary 8s ago, backup1 Ready 14s ago, backup2 Awaiting validation.
    let primary_text = collect_all_text(rt, view::MAP_CONNECTION_PRIMARY_AGE_KEY);
    assert!(
        primary_text.contains("8s ago"),
        "expected primary age 8s ago, got {primary_text:?}"
    );
    let backup1_text = collect_all_text(rt, &view::connection_backup_key("path-out-1-b1"));
    assert!(
        backup1_text.contains("Ready") && backup1_text.contains("Validated 14s ago"),
        "expected backup1 Ready + Validated 14s ago, got {backup1_text:?}"
    );
    let backup2_text = collect_all_text(rt, &view::connection_backup_key("path-out-1-b2"));
    assert!(
        backup2_text.contains("Awaiting validation"),
        "expected backup2 Awaiting validation, got {backup2_text:?}"
    );
    assert!(
        rt.find(view::MAP_STALE_NOTICE_KEY).is_none(),
        "fresh stream must not show stale notice"
    );

    // Advance injected clock by 10 s and deliver a 10 s local stream heartbeat (revision 10).
    // Stream stays fresh, while BOTH primary and backup ages advance by +10 s (never refreshed!).
    rt.frame(10.0);
    rt.update(|w, _| {
        w.land_local_connectivity_heartbeat(LocalConnectivityHeartbeat { revision: 10 });
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.network_map.snapshot().connectivity_stream_stale);
    assert!(rt.find(view::MAP_STALE_NOTICE_KEY).is_none());
    let primary_after_hb = collect_all_text(rt, view::MAP_CONNECTION_PRIMARY_AGE_KEY);
    assert!(
        primary_after_hb.contains("18s ago"),
        "delivery heartbeat must NOT refresh primary response age; got {primary_after_hb:?}"
    );
    let backup1_after_hb = collect_all_text(rt, &view::connection_backup_key("path-out-1-b1"));
    assert!(
        backup1_after_hb.contains("Validated 24s ago"),
        "delivery heartbeat must NOT refresh backup validation age; got {backup1_after_hb:?}"
    );

    // Advance another 10 s + heartbeat -> still fresh (20 s total), ages now 28 s and 34 s.
    rt.frame(10.0);
    rt.update(|w, _| {
        w.land_local_connectivity_heartbeat(LocalConnectivityHeartbeat { revision: 10 });
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.network_map.snapshot().connectivity_stream_stale);
    assert!(collect_all_text(rt, view::MAP_CONNECTION_PRIMARY_AGE_KEY).contains("28s ago"));
    assert!(
        collect_all_text(rt, &view::connection_backup_key("path-out-1-b1"))
            .contains("Validated 34s ago")
    );

    // Now stop sending heartbeats and advance 30 s (DEFAULT_LOCAL_STREAM_STALE_AFTER).
    // Live claims must be withdrawn immediately, Temporarily stale banner shown, saved pairings
    // preserved, and a fresh resnapshot requested.
    let _ = asked(&mut replies);
    rt.frame(30.1);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.network_map.snapshot().connectivity_stream_stale);
    assert_eq!(rt.state.network_map.snapshot().live_connection_count(), 0);
    assert!(
        rt.state
            .network_map
            .snapshot()
            .outgoing(STUDIO_FP, "Studio")
            .is_some(),
        "saved pairings must stay visible while stream is temporarily stale"
    );
    let stale_text = collect_all_text(rt, view::MAP_STALE_NOTICE_KEY);
    assert!(
        stale_text.contains("Temporarily stale"),
        "expected Temporarily stale notice, got {stale_text:?}"
    );
    let asks = asked(&mut replies);
    assert!(
        asks.iter()
            .any(|a| matches!(a, Ask::Own(OwnRequest::ResnapshotLocalConnectivity))),
        "30 s stall must request ResnapshotLocalConnectivity; got {asks:?}"
    );
}

#[test]
fn heartbeat_revision_gap_marks_stale_and_old_revisions_are_rejected() {
    let mut opening = Opening::new().open();
    let rt = &mut opening.rt;
    let mut replies = running(rt);
    crate::testing::pose(rt, "network-map-connection-inspector");
    rt.frame(1.0 / 60.0);
    let _ = asked(&mut replies);

    // 1. Old heartbeat revision (9 < 10) is ignored and must NOT reset the 30 s stale timer.
    rt.frame(20.0);
    rt.update(|w, _| {
        w.land_local_connectivity_heartbeat(LocalConnectivityHeartbeat { revision: 9 });
    });
    rt.frame(11.0);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.network_map.snapshot().connectivity_stream_stale,
        "old heartbeat revision must not keep stream alive past 30 s"
    );

    // Recover via fresh snapshot at revision 15.
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 15,
            connections: vec![LiveConnectionRecord {
                connection_id: "conn-out-15".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance::new("path-15", ServingPathKind::DirectQuic)),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::Idle,
                subscriptions: Vec::new(),
                missing_evidence: Vec::new(),
            }],
            remotes: Vec::new(),
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.network_map.snapshot().connectivity_stream_stale);
    assert_eq!(rt.state.network_map.snapshot().live_connection_count(), 1);
    let _ = asked(&mut replies);

    // 2. Forward revision gap heartbeat (17 > 15) immediately marks stale, withdraws live claims,
    //    keeps saved pairings, and requests a fresh resnapshot.
    rt.update(|w, _| {
        w.land_local_connectivity_heartbeat(LocalConnectivityHeartbeat { revision: 17 });
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.network_map.snapshot().connectivity_stream_stale);
    assert_eq!(rt.state.network_map.snapshot().live_connection_count(), 0);
    assert!(
        rt.state
            .network_map
            .snapshot()
            .outgoing(STUDIO_FP, "Studio")
            .is_some()
    );
    let asks = asked(&mut replies);
    assert!(
        asks.iter()
            .any(|a| matches!(a, Ask::Own(OwnRequest::ResnapshotLocalConnectivity))),
        "forward heartbeat revision gap must request ResnapshotLocalConnectivity; got {asks:?}"
    );

    // 3. Stale scene renders Temporarily stale banner cleanly.
    crate::testing::pose(rt, "network-map-stale");
    rt.frame(1.0 / 60.0);
    assert!(collect_all_text(rt, view::MAP_STALE_NOTICE_KEY).contains("Temporarily stale"));
}

#[test]
fn closed_one_window_and_two_window_runs_share_delivery_with_zero_extra_network_work() {
    fn count_asks(asks: &[Ask]) -> (usize, usize, usize, usize) {
        let mut subscribes = 0;
        let mut unsubscribes = 0;
        let mut passive_reads = 0;
        let mut active_probes = 0;
        for ask in asks {
            match ask {
                Ask::Own(OwnRequest::SubscribeLocalConnectivity) => subscribes += 1,
                Ask::Own(OwnRequest::UnsubscribeLocalConnectivity) => unsubscribes += 1,
                Ask::Own(OwnRequest::ReadPassiveServingDiagnostics { .. }) => passive_reads += 1,
                Ask::Own(OwnRequest::CheckRemoteConnectivity { .. }) => active_probes += 1,
                _ => {}
            }
        }
        (subscribes, unsubscribes, passive_reads, active_probes)
    }

    let make_studio = || {
        make_remote(
            "Studio",
            STUDIO_FP,
            RemoteStatus::Available,
            Some(operate_grant()),
        )
    };

    // 1. Closed run: 0 subscriptions, 0 passive reads, 0 active probes over 3 s of injected clock.
    let (mut closed_rt, mut closed_replies) = attach_with_pairings(vec![make_studio()], Vec::new());
    let _ = asked(&mut closed_replies);
    for _ in 0..3 {
        closed_rt.frame(1.0);
    }
    assert_eq!(
        count_asks(&asked(&mut closed_replies)),
        (0, 0, 0, 0),
        "closed map must perform zero subscriptions, passive reads, or network probes"
    );

    // 2. One-window run: 1 SubscribeLocalConnectivity, shared 1s passive reads, 0 active probes.
    let (mut one_rt, mut one_replies) = attach_with_pairings(vec![make_studio()], Vec::new());
    let _ = asked(&mut one_replies);
    press(&mut one_rt, NETWORK_MAP_BUTTON_KEY);
    let open_asks = asked(&mut one_replies);
    let (sub_1, unsub_1, _, probes_1) = count_asks(&open_asks);
    assert_eq!(sub_1, 1, "one-window open subscribes exactly once");
    assert_eq!(unsub_1, 0);
    assert_eq!(probes_1, 0, "opening map must never probe or dial");
    for _ in 0..3 {
        one_rt.frame(1.0);
    }
    let (_, _, one_window_reads, one_window_probes) = count_asks(&asked(&mut one_replies));
    assert_eq!(one_window_probes, 0);
    assert!(
        one_window_reads >= 2,
        "one-window run drives shared 1s passive sampler"
    );

    // 3. Two-window run (in-place + detached): opening the 2nd window MUST NOT send a second
    //    SubscribeLocalConnectivity or duplicate ReadPassiveServingDiagnostics, and MUST keep the
    //    exact same shared 1s sampler cadence and zero active probes.
    let (mut two_rt, mut two_replies) = attach_with_pairings(vec![make_studio()], Vec::new());
    let _ = asked(&mut two_replies);
    press(&mut two_rt, NETWORK_MAP_BUTTON_KEY);
    let _ = asked(&mut two_replies);

    // Open a detached second map window while the in-place map is already open.
    two_rt.update(|w, tx| {
        w.open_network_map_window(&MapTarget::InPlace, tx);
    });
    two_rt.frame(1.0 / 60.0);
    let detached_keys = two_rt.state.network_map.detached_keys();
    assert_eq!(detached_keys.len(), 1, "second map window opens");
    let second_open_asks = asked(&mut two_replies);
    assert_eq!(
        count_asks(&second_open_asks),
        (0, 0, 0, 0),
        "opening a second map window must share the active subscription without duplicate requests; got {second_open_asks:?}"
    );

    for _ in 0..3 {
        two_rt.frame(1.0);
    }
    let (two_subs, two_unsubs, two_window_reads, two_window_probes) =
        count_asks(&asked(&mut two_replies));
    assert_eq!(two_subs, 0);
    assert_eq!(two_unsubs, 0);
    assert_eq!(two_window_probes, 0);
    assert_eq!(
        two_window_reads, one_window_reads,
        "two-window run must share the exact same sampler cadence as one-window run"
    );

    // Closing the in-place window while the detached window remains open MUST NOT unsubscribe yet.
    press(&mut two_rt, NETWORK_MAP_BUTTON_KEY);
    let after_first_close = asked(&mut two_replies);
    assert_eq!(
        count_asks(&after_first_close).1,
        0,
        "closing first window while second remains open must keep shared delivery alive"
    );

    // Closing the last (detached) window MUST unsubscribe immediately.
    let key = detached_keys[0].clone();
    two_rt.update(|w, _| {
        w.network_map.close_detached(&key);
        w.sync_local_connectivity_subscription();
    });
    let after_last_close = asked(&mut two_replies);
    assert_eq!(
        count_asks(&after_last_close).1,
        1,
        "closing the last map window must unsubscribe immediately"
    );
}

#[test]
fn stalled_sse_goes_stale_despite_1s_discovery_polls_and_rejects_delayed_old_revision_after_drop() {
    let mut opening = Opening::new().open();
    let rt = &mut opening.rt;
    let mut replies = running(rt);
    crate::testing::pose(rt, "network-map-connection-inspector");
    rt.frame(1.0 / 60.0);
    let _ = asked(&mut replies);

    // 1. Simulate 1 s passive LAN discovery polls arriving with `local_snapshot: Some(...)`
    //    every 5 s while the SSE stream is completely silent (no SSE snapshots or heartbeats).
    //    Those unrelated 1 s polls MUST NOT reset SSE stream progress or prevent 30 s staleness.
    for tick in 1..=6u64 {
        rt.frame(5.0);
        rt.update(|w, _| {
            w.land_passive_serving_diagnostics(
                Some(tick),
                Some(tick),
                PassiveStandingUpdate::Unchanged,
                Vec::new(),
            );
            w.land_passive_local_snapshot_fallback(LocalConnectivitySnapshot {
                server_epoch: 1,
                revision: 10,
                connections: Vec::new(),
                remotes: Vec::new(),
                incoming_history: Vec::new(),
                ..Default::default()
            });
        });
        rt.frame(1.0 / 60.0);
    }
    assert!(
        rt.state.network_map.snapshot().connectivity_stream_stale,
        "stalled SSE stream must go stale after 30 s even while 1 s passive polls keep arriving"
    );
    assert_eq!(rt.state.network_map.snapshot().live_connection_count(), 0);
    let asks = asked(&mut replies);
    assert!(
        asks.iter()
            .any(|a| matches!(a, Ask::Own(OwnRequest::ResnapshotLocalConnectivity))),
        "stalled SSE stream must request ResnapshotLocalConnectivity"
    );

    // 2. While stale after stream loss on the SAME server_epoch (1), a delayed older reply
    //    (revision 9 < 10) MUST BE REJECTED rather than clearing staleness!
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 9,
            connections: vec![LiveConnectionRecord {
                connection_id: "conn-out-stale".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance::new("path-old", ServingPathKind::DirectQuic)),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::Idle,
                subscriptions: Vec::new(),
                missing_evidence: Vec::new(),
            }],
            remotes: Vec::new(),
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.network_map.snapshot().connectivity_stream_stale,
        "delayed older revision after stream loss must be rejected and leave stream stale"
    );
    assert_eq!(rt.state.network_map.snapshot().live_connection_count(), 0);

    // 3. A fresh resnapshot at revision >= 10 on the same server_epoch IS accepted and
    //    restores live observations cleanly.
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 10,
            connections: vec![LiveConnectionRecord {
                connection_id: "conn-in-missing-backups".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Incoming,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: None,
                peer_id: Some(STUDIO_FP.to_owned()),
                primary: Some(PathInstance::new("path-in-10", ServingPathKind::DirectTcp)),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Incomplete,
                work_state: ConnectionWorkState::Idle,
                subscriptions: Vec::new(),
                missing_evidence: vec![shaman_protocol::MissingConnectionEvidence::Backups],
            }],
            remotes: Vec::new(),
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.update(|w, _| {
        let snap = w.network_map.snapshot().clone();
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .select(
                MapSelection::Connection {
                    fingerprint: STUDIO_FP.to_owned(),
                    direction: ConnectionDirection::Incoming,
                    pairing_key: STUDIO_FP.to_owned(),
                    connection_id: "conn-in-missing-backups".to_owned(),
                },
                &snap,
            );
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.network_map.snapshot().connectivity_stream_stale);
    assert_eq!(rt.state.network_map.snapshot().live_connection_count(), 1);
    let inspector_text = collect_all_text(rt, view::MAP_INSPECTOR_KEY);
    assert!(
        inspector_text.contains("Backup evidence unavailable"),
        "incoming connection with MissingConnectionEvidence::Backups must not falsely claim 'No known backups'; got {inspector_text:?}"
    );
}

#[test]
fn remote_topology_scenes_display_attributed_identities_directions_coverage_and_no_admin() {
    use super::view::{
        MAP_COVERAGE_BANNER_KEY, MAP_INSPECTOR_KEY, MAP_LIST_COVERAGE_KEY, MAP_LIST_DISCOVERED_KEY,
        list_discovered_machine_key,
    };
    use crate::testing::{element, pose};

    const NAS_FP: &str = "dddd4444eeee5555ffff66667777888899990000aaaa1111bbbb2222cccc3333";

    // 1. Graph scene renders coverage banner and discovered nodes/edges.
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "network-map-remote-topology");
    let coverage = element(&rt, MAP_COVERAGE_BANNER_KEY);
    let coverage_text = collect_all_text(&rt, MAP_COVERAGE_BANNER_KEY);
    assert!(
        coverage_text.contains("1 of 3 servers reporting"),
        "expected coverage summary in banner; got {coverage_text:?} (rect={:?})",
        coverage.rect
    );
    assert!(coverage_text.contains("Studio · Reporting"));
    assert!(coverage_text.contains("Mini · Not connected · no existing connection"));
    assert!(coverage_text.contains("Lab · Access restricted · network read not allowed"));
    assert!(!coverage_text.to_ascii_lowercase().contains("version"));
    assert!(!coverage_text.to_ascii_lowercase().contains("floor"));

    // 2. List scene renders source coverage and discovered machines with attribution.
    pose(&mut rt, "network-map-remote-topology-list");
    let list_cov = collect_all_text(&rt, MAP_LIST_COVERAGE_KEY);
    assert!(list_cov.contains("1 of 3 servers reporting"));
    let list_disc = collect_all_text(&rt, MAP_LIST_DISCOVERED_KEY);
    assert!(list_disc.contains("NAS"));
    assert!(list_disc.contains("Studio → NAS · Idle"));
    assert!(list_disc.contains("Reported by Studio"));
    assert!(list_disc.contains("iPhone → Studio · Connected"));
    let _nas_row = element(&rt, &list_discovered_machine_key(NAS_FP));

    // 3. Discovered inspector shows attributed identity, direction, no-access note,
    //    and ZERO administration or session actions.
    pose(&mut rt, "network-map-discovered-inspector");
    let inspector_text = collect_all_text(&rt, MAP_INSPECTOR_KEY);
    assert!(inspector_text.contains("NAS"));
    assert!(inspector_text.contains("Discovered"));
    assert!(inspector_text.contains(NAS_FP));
    assert!(inspector_text.contains("Studio"));
    assert!(inspector_text.contains("No administration or session access"));
    assert!(
        !inspector_text.contains("Open in Settings"),
        "discovered machine must not offer Settings administration: {inspector_text}"
    );
    assert!(
        !inspector_text.contains("Check connectivity"),
        "discovered machine must not offer connectivity checks: {inspector_text}"
    );
    assert!(
        !inspector_text.contains("New sessions"),
        "discovered machine must not offer session/landing access: {inspector_text}"
    );
}

#[test]
fn remote_topology_purges_on_withdrawal_preserves_independent_sources_rejects_delayed_replies_and_clears_on_last_close()
 {
    use crate::testing::pose;
    use shaman_protocol::{
        DisclosedConnectivity, DisclosedDirection, DisclosedRelationship,
        RemoteNetworkTopologySnapshot, RemoteTopologyReport, ReporterCoverage,
        ReporterCoverageState,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";
    const LAPTOP_FP: &str = "bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000aaaa1111";
    const NAS_FP: &str = "dddd4444eeee5555ffff66667777888899990000aaaa1111bbbb2222cccc3333";

    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "network-map");

    // 1. Land revision 1 where BOTH Studio and Laptop report NAS independently.
    let rev1 = RemoteNetworkTopologySnapshot {
        server_epoch: 1,
        revision: 1,
        coverage: vec![
            ReporterCoverage {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: "Studio".to_owned(),
                state: ReporterCoverageState::Reporting,
                disclosed_relationship_count: 1,
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(0),
                expires_in_ms: None,
            },
            ReporterCoverage {
                reporter_fingerprint: LAPTOP_FP.to_owned(),
                reporter_name: "Laptop".to_owned(),
                state: ReporterCoverageState::Reporting,
                disclosed_relationship_count: 1,
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(0),
                expires_in_ms: None,
            },
        ],
        reports: vec![
            RemoteTopologyReport {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: "Studio".to_owned(),
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(0),
                relationships: vec![DisclosedRelationship {
                    direction: DisclosedDirection::Outgoing,
                    peer_fingerprint: NAS_FP.to_owned(),
                    peer_name: "NAS".to_owned(),
                    connectivity: DisclosedConnectivity::Idle,
                    connections: Vec::new(),
                    recent_changes: Vec::new(),
                    history_truncated: false,
                }],
                history_gap: false,
            },
            RemoteTopologyReport {
                reporter_fingerprint: LAPTOP_FP.to_owned(),
                reporter_name: "Laptop".to_owned(),
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(0),
                relationships: vec![DisclosedRelationship {
                    direction: DisclosedDirection::Outgoing,
                    peer_fingerprint: NAS_FP.to_owned(),
                    peer_name: "NAS".to_owned(),
                    connectivity: DisclosedConnectivity::Connected,
                    connections: Vec::new(),
                    recent_changes: Vec::new(),
                    history_truncated: false,
                }],
                history_gap: false,
            },
        ],
    };
    rt.update(|w, _| {
        w.land_remote_topology_snapshot(rev1.clone());
        let snap = w.network_map.snapshot().clone();
        let map = w.network_map.window_mut(&MapTarget::InPlace).unwrap();
        map.select(
            MapSelection::DiscoveredMachine {
                fingerprint: NAS_FP.to_owned(),
            },
            &snap,
        );
        map.select(
            MapSelection::ReportedRelationship {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                direction: DisclosedDirection::Outgoing,
                peer_fingerprint: NAS_FP.to_owned(),
            },
            &snap,
        );
    });
    rt.frame(1.0 / 60.0);

    // 2. Studio withdraws (revision 2), while Laptop still independently reports NAS.
    let rev2 = RemoteNetworkTopologySnapshot {
        server_epoch: 1,
        revision: 2,
        coverage: vec![
            ReporterCoverage {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: "Studio".to_owned(),
                state: ReporterCoverageState::AccessRestricted,
                disclosed_relationship_count: 0,
                stale: false,
                delayed: false,
                last_progress_age_ms: None,
                expires_in_ms: None,
            },
            ReporterCoverage {
                reporter_fingerprint: LAPTOP_FP.to_owned(),
                reporter_name: "Laptop".to_owned(),
                state: ReporterCoverageState::Reporting,
                disclosed_relationship_count: 1,
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(0),
                expires_in_ms: None,
            },
        ],
        reports: vec![RemoteTopologyReport {
            reporter_fingerprint: LAPTOP_FP.to_owned(),
            reporter_name: "Laptop".to_owned(),
            stale: false,
            delayed: false,
            last_progress_age_ms: Some(0),
            relationships: vec![DisclosedRelationship {
                direction: DisclosedDirection::Outgoing,
                peer_fingerprint: NAS_FP.to_owned(),
                peer_name: "NAS".to_owned(),
                connectivity: DisclosedConnectivity::Connected,
                connections: Vec::new(),
                recent_changes: Vec::new(),
                history_truncated: false,
            }],
            history_gap: false,
        }],
    };
    rt.update(|w, _| {
        w.land_remote_topology_snapshot(rev2.clone());
    });
    rt.frame(1.0 / 60.0);

    {
        let w = &rt.state;
        let snap = w.network_map.snapshot();
        // NAS is preserved via Laptop's independent authorised report.
        let nas = snap
            .discovered_machine(NAS_FP)
            .expect("NAS preserved via Laptop");
        assert_eq!(nas.reporters, vec!["Laptop".to_owned()]);
        // Studio -> NAS was immediately purged from selection and navigation history.
        let map = w.network_map.window(&MapTarget::InPlace).unwrap();
        assert_eq!(map.selection, MapSelection::ThisMachine);
        assert!(
            !map.history.iter().any(|entry| matches!(
                &entry.selection,
                MapSelection::ReportedRelationship { reporter_fingerprint, .. }
                    if reporter_fingerprint == STUDIO_FP
            )),
            "withdrawn Studio -> NAS must be purged from navigation history"
        );
    }

    // Select NAS again, then withdraw Laptop's report too (revision 3).
    let rev3 = RemoteNetworkTopologySnapshot {
        server_epoch: 1,
        revision: 3,
        coverage: vec![
            ReporterCoverage {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: "Studio".to_owned(),
                state: ReporterCoverageState::AccessRestricted,
                disclosed_relationship_count: 0,
                stale: false,
                delayed: false,
                last_progress_age_ms: None,
                expires_in_ms: None,
            },
            ReporterCoverage {
                reporter_fingerprint: LAPTOP_FP.to_owned(),
                reporter_name: "Laptop".to_owned(),
                state: ReporterCoverageState::NoExistingConnection,
                disclosed_relationship_count: 0,
                stale: false,
                delayed: false,
                last_progress_age_ms: None,
                expires_in_ms: None,
            },
        ],
        reports: Vec::new(),
    };
    rt.update(|w, _| {
        let snap = w.network_map.snapshot().clone();
        let map = w.network_map.window_mut(&MapTarget::InPlace).unwrap();
        map.select(
            MapSelection::DiscoveredMachine {
                fingerprint: NAS_FP.to_owned(),
            },
            &snap,
        );
        w.land_remote_topology_snapshot(rev3);
    });
    rt.frame(1.0 / 60.0);

    {
        let w = &rt.state;
        let snap = w.network_map.snapshot();
        assert!(snap.discovered_machines.is_empty());
        assert!(snap.reported_relationships.is_empty());
        let map = w.network_map.window(&MapTarget::InPlace).unwrap();
        assert_eq!(map.selection, MapSelection::ThisMachine);
        assert!(
            !map.history
                .iter()
                .any(|entry| matches!(entry.selection, MapSelection::DiscoveredMachine { .. })),
            "purged NAS must be removed from navigation history"
        );
    }

    // 3. Delayed replies (rev1, rev2) MUST be rejected and cannot resurrect NAS!
    rt.update(|w, _| {
        w.land_remote_topology_snapshot(rev1);
        w.land_remote_topology_snapshot(rev2);
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state
            .network_map
            .snapshot()
            .discovered_machines
            .is_empty(),
        "delayed replies must never resurrect purged discovered machines"
    );

    // 4. Land rev4 with NAS, then close the last map window -> remote state is
    //    immediately cleared and subsequent updates while closed are ignored!
    let rev4 = RemoteNetworkTopologySnapshot {
        server_epoch: 1,
        revision: 4,
        coverage: vec![ReporterCoverage {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            state: ReporterCoverageState::Reporting,
            disclosed_relationship_count: 1,
            stale: false,
            delayed: false,
            last_progress_age_ms: Some(0),
            expires_in_ms: None,
        }],
        reports: vec![RemoteTopologyReport {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            stale: false,
            delayed: false,
            last_progress_age_ms: Some(0),
            relationships: vec![DisclosedRelationship {
                direction: DisclosedDirection::Outgoing,
                peer_fingerprint: NAS_FP.to_owned(),
                peer_name: "NAS".to_owned(),
                connectivity: DisclosedConnectivity::Idle,
                connections: Vec::new(),
                recent_changes: Vec::new(),
                history_truncated: false,
            }],
            history_gap: false,
        }],
    };
    rt.update(|w, tx| {
        w.land_remote_topology_snapshot(rev4);
        assert_eq!(w.network_map.snapshot().discovered_machines.len(), 1);
        w.close_network_map(tx);
    });
    rt.frame(1.0 / 60.0);

    {
        let w = &rt.state;
        assert!(!w.network_map.any_open());
        assert!(
            w.network_map.snapshot().discovered_machines.is_empty(),
            "closing last map must clear discovered machines"
        );
        assert!(
            w.network_map.snapshot().coverage.is_empty(),
            "closing last map must clear remote coverage"
        );
    }

    // A late snapshot arriving after last map close must also be rejected.
    let rev5 = RemoteNetworkTopologySnapshot {
        server_epoch: 1,
        revision: 5,
        coverage: vec![ReporterCoverage {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            state: ReporterCoverageState::Reporting,
            disclosed_relationship_count: 1,
            stale: false,
            delayed: false,
            last_progress_age_ms: Some(0),
            expires_in_ms: None,
        }],
        reports: Vec::new(),
    };
    rt.update(|w, _| {
        w.land_remote_topology_snapshot(rev5);
    });
    assert!(rt.state.network_map.snapshot().coverage.is_empty());
}

#[test]
fn remote_topology_accepts_restarted_server_new_epoch_while_rejecting_stale_same_epoch_revisions() {
    use crate::testing::pose;
    use shaman_protocol::{
        DisclosedConnectivity, DisclosedDirection, DisclosedRelationship,
        RemoteNetworkTopologySnapshot, RemoteTopologyReport, ReporterCoverage,
        ReporterCoverageState,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";
    const NAS_FP: &str = "dddd4444eeee5555ffff66667777888899990000aaaa1111bbbb2222cccc3333";

    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "network-map");

    // 1. Land revision 5 from Server epoch 100.
    let epoch1_rev5 = RemoteNetworkTopologySnapshot {
        server_epoch: 100,
        revision: 5,
        coverage: vec![ReporterCoverage {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            state: ReporterCoverageState::Reporting,
            disclosed_relationship_count: 1,
            stale: false,
            delayed: false,
            last_progress_age_ms: Some(0),
            expires_in_ms: None,
        }],
        reports: vec![RemoteTopologyReport {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            stale: false,
            delayed: false,
            last_progress_age_ms: Some(0),
            relationships: vec![DisclosedRelationship {
                direction: DisclosedDirection::Outgoing,
                peer_fingerprint: NAS_FP.to_owned(),
                peer_name: "NAS".to_owned(),
                connectivity: DisclosedConnectivity::Idle,
                connections: Vec::new(),
                recent_changes: Vec::new(),
                history_truncated: false,
            }],
            history_gap: false,
        }],
    };
    rt.update(|w, _| w.land_remote_topology_snapshot(epoch1_rev5));
    assert_eq!(rt.state.network_map.snapshot().discovered_machines.len(), 1);

    // 2. Delayed older revision 3 within the SAME epoch 100 is rejected.
    let epoch1_rev3 = RemoteNetworkTopologySnapshot {
        server_epoch: 100,
        revision: 3,
        coverage: Vec::new(),
        reports: Vec::new(),
    };
    rt.update(|w, _| w.land_remote_topology_snapshot(epoch1_rev3));
    assert_eq!(
        rt.state.network_map.snapshot().discovered_machines.len(),
        1,
        "stale revision within the same server epoch must be rejected"
    );

    // 3. Server restarts with a fresh random epoch 200 and revision 1 -> MUST be accepted immediately!
    let epoch2_rev1 = RemoteNetworkTopologySnapshot {
        server_epoch: 200,
        revision: 1,
        coverage: vec![ReporterCoverage {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            state: ReporterCoverageState::NoExistingConnection,
            disclosed_relationship_count: 0,
            stale: false,
            delayed: false,
            last_progress_age_ms: None,
            expires_in_ms: None,
        }],
        reports: Vec::new(),
    };
    rt.update(|w, _| w.land_remote_topology_snapshot(epoch2_rev1));
    assert!(
        rt.state
            .network_map
            .snapshot()
            .discovered_machines
            .is_empty(),
        "restarted server (new epoch, revision 1) must be accepted immediately"
    );
    assert_eq!(
        rt.state.network_map.snapshot().coverage[0].state,
        ReporterCoverageState::NoExistingConnection
    );

    // 4. Duplicate revision 1 within epoch 200 is still rejected.
    let epoch2_dup = RemoteNetworkTopologySnapshot {
        server_epoch: 200,
        revision: 1,
        coverage: Vec::new(),
        reports: Vec::new(),
    };
    rt.update(|w, _| w.land_remote_topology_snapshot(epoch2_dup));
    assert_eq!(rt.state.network_map.snapshot().coverage.len(), 1);

    // 5. Reconnecting (ManagedEvent::Connected -> reset_remote_topology_epoch)
    //    clears remote state and resets epoch fence.
    rt.update(|w, _| w.reset_remote_topology_epoch());
    assert!(rt.state.network_map.snapshot().coverage.is_empty());
}

#[test]
fn recent_changes_timeline_separates_a_and_b_keeps_graph_live_and_links_replacement_on_closure() {
    use shaman_protocol::{
        BackupEvidence, ConnectivityHistory, ConnectivityHistoryEvent, ConnectivityTransitionKind,
        EMPTY_CONNECTIVITY_HISTORY_MESSAGE, PathInstance, RelayLegCarrier,
        RemoteConnectivitySnapshot, RemoteDiagnosticReason,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    // Build real bounded in-memory history while the map is CLOSED:
    // A and B change independently, A has a reversal (UDP -> WebSocket -> UDP) and a repeat count,
    // plus a pairing-level explicit check completion.
    let mut history = ConnectivityHistory::default();
    history.record_event(
        "Studio",
        ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::Connected)
            .with_connection_id("conn-out-A")
            .with_path(Some(ServingPathKind::DirectQuic)),
        1_000,
    );
    history.record_event(
        "Studio",
        ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::Connected)
            .with_connection_id("conn-out-B")
            .with_path(Some(ServingPathKind::DirectQuic)),
        2_000,
    );
    history.record_event(
        "Studio",
        ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::BackupReady)
            .with_connection_id("conn-out-A")
            .with_path(Some(ServingPathKind::RelayQuic))
            .with_carrier(Some(RelayLegCarrier::Udp)),
        5_000,
    );
    history.record_event(
        "Studio",
        ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::PathChanged)
            .with_connection_id("conn-out-A")
            .with_previous_path(Some(ServingPathKind::DirectQuic))
            .with_path(Some(ServingPathKind::RelayQuic))
            .with_carrier(Some(RelayLegCarrier::Udp))
            .with_reason(RemoteDiagnosticReason::StalePath),
        10_000,
    );
    // Independent event on B (must not appear in A's timeline or combine with A).
    history.record_event(
        "Studio",
        ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::BackupLost)
            .with_connection_id("conn-out-B")
            .with_path(Some(ServingPathKind::RelayQuic))
            .with_reason(RemoteDiagnosticReason::ValidationFailure),
        12_000,
    );
    // Repeated carrier change on A (coalesces to ×2), then reversal back to UDP.
    history.record_event(
        "Studio",
        ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::CarrierChanged)
            .with_connection_id("conn-out-A")
            .with_path(Some(ServingPathKind::RelayQuic))
            .with_carrier(Some(RelayLegCarrier::WebSocket))
            .with_reason(RemoteDiagnosticReason::StalePath),
        15_000,
    );
    history.record_event(
        "Studio",
        ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::CarrierChanged)
            .with_connection_id("conn-out-A")
            .with_path(Some(ServingPathKind::RelayQuic))
            .with_carrier(Some(RelayLegCarrier::WebSocket))
            .with_reason(RemoteDiagnosticReason::StalePath),
        18_000,
    );
    history.record_event(
        "Studio",
        ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::CarrierChanged)
            .with_connection_id("conn-out-A")
            .with_path(Some(ServingPathKind::RelayQuic))
            .with_carrier(Some(RelayLegCarrier::Udp)),
        22_000,
    );
    // Local pairing-level check completion.
    history.record_event(
        "Studio",
        ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::CheckCompleted),
        25_000,
    );

    let (mut rt, _replies) = attach_with_pairings(
        vec![make_remote(
            "Studio",
            STUDIO_FP,
            RemoteStatus::Available,
            Some(operate_grant()),
        )],
        Vec::new(),
    );
    // Map is STILL closed; land the snapshot captured while closed, then open the map.
    let initial_entries = history.entries_for_remote("Studio", 30_000);
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 10,
            connections: vec![
                LiveConnectionRecord {
                    connection_id: "conn-out-A".to_owned(),
                    correlation_id: None,
                    direction: ConnectionDirection::Outgoing,
                    peer_fingerprint: STUDIO_FP.to_owned(),
                    remote_alias: Some("Studio".to_owned()),
                    peer_id: None,
                    primary: Some(PathInstance {
                        path_id: "path-out-A-r2".to_owned(),
                        kind: ServingPathKind::RelayQuic,
                        this_device_carrier: Some(RelayLegCarrier::Udp),
                        remote_carrier: None,
                        last_response_age_ms: None,
                        latency: shaman_protocol::PathLatencyReading::AwaitingMeasurement,
                        loss: shaman_protocol::PathLossReading::Unavailable,
                        traffic_counters: None,
                        tailscale_match: None,
                    }),
                    backups: Vec::new(),
                    backup_evidence: BackupEvidence::Complete,
                    work_state: ConnectionWorkState::CarryingWork,
                    subscriptions: Vec::new(),
                    missing_evidence: Vec::new(),
                },
                LiveConnectionRecord {
                    connection_id: "conn-out-B".to_owned(),
                    correlation_id: None,
                    direction: ConnectionDirection::Outgoing,
                    peer_fingerprint: STUDIO_FP.to_owned(),
                    remote_alias: Some("Studio".to_owned()),
                    peer_id: None,
                    primary: Some(PathInstance::new(
                        "path-out-B-r1",
                        ServingPathKind::DirectQuic,
                    )),
                    backups: Vec::new(),
                    backup_evidence: BackupEvidence::Complete,
                    work_state: ConnectionWorkState::CarryingWork,
                    subscriptions: Vec::new(),
                    missing_evidence: Vec::new(),
                },
            ],
            remotes: vec![RemoteConnectivitySnapshot {
                remote: "Studio".to_owned(),
                history: initial_entries,
                ..RemoteConnectivitySnapshot::default()
            }],
            incoming_history: Vec::new(),
            ..Default::default()
        });
        w.pose_network_map(
            MapSelection::Connection {
                fingerprint: STUDIO_FP.to_owned(),
                direction: ConnectionDirection::Outgoing,
                pairing_key: "Studio".to_owned(),
                connection_id: "conn-out-A".to_owned(),
            },
            MapPresentation::Graph,
        );
    });
    rt.frame(1.0 / 60.0);

    // Recent changes starts collapsed on a newly selected live connection (first three sections
    // visible, rest expandable; #1253).
    assert!(rt.find(view::MAP_RECENT_CHANGES_LIST_KEY).is_none());
    press(&mut rt, view::MAP_RECENT_CHANGES_TOGGLE_KEY);
    rt.frame(1.0 / 60.0);

    let list_text = collect_all_text(&rt, view::MAP_RECENT_CHANGES_LIST_KEY);
    assert!(list_text.contains("Connected"), "{list_text}");
    assert!(list_text.contains("Backup ready"), "{list_text}");
    assert!(list_text.contains("Path changed"), "{list_text}");
    assert!(list_text.contains("stale path"), "{list_text}");
    assert!(list_text.contains("WebSocket"), "{list_text}");
    assert!(list_text.contains("×2"), "{list_text}");
    assert!(list_text.contains("UDP"), "{list_text}");
    assert!(list_text.contains("Check completed"), "{list_text}");
    // B's independent BackupLost event MUST NOT appear in A's timeline.
    assert!(
        !list_text.contains("Backup lost"),
        "B's events must never leak into A's timeline: {list_text}"
    );
    // Zero identifying details (remote name, fingerprint, IPs) in timeline rows.
    assert!(!list_text.contains("Studio"), "{list_text}");
    assert!(!list_text.contains(STUDIO_FP), "{list_text}");

    // Select a history event to see its explanation, then deliver a LIVE update moving A's
    // carrier to WebSocket: the graph and inspector primary path stay live while history detail
    // remains open (#1253, #1281).
    let repeated_seq = rt
        .state
        .network_map
        .snapshot
        .connection_history(
            STUDIO_FP,
            ConnectionDirection::Outgoing,
            "Studio",
            "conn-out-A",
        )
        .iter()
        .find(|e| e.repeat_count == 2)
        .expect("coalesced ×2 event present")
        .sequence;
    press(&mut rt, &view::inspector_history_event_key(repeated_seq));
    rt.frame(1.0 / 60.0);
    let detail_text = collect_all_text(&rt, view::MAP_HISTORY_DETAIL_KEY);
    assert!(detail_text.contains("Repeated 2 times."), "{detail_text}");
    assert!(
        detail_text.contains("Graph continues showing live connectivity."),
        "{detail_text}"
    );

    // Live update arrives while history event is selected: primary carrier switches to WebSocket.
    let after_live_entries = history.entries_for_remote("Studio", 35_000);
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 11,
            connections: vec![
                LiveConnectionRecord {
                    connection_id: "conn-out-A".to_owned(),
                    correlation_id: None,
                    direction: ConnectionDirection::Outgoing,
                    peer_fingerprint: STUDIO_FP.to_owned(),
                    remote_alias: Some("Studio".to_owned()),
                    peer_id: None,
                    primary: Some(PathInstance {
                        path_id: "path-out-A-r2".to_owned(),
                        kind: ServingPathKind::RelayQuic,
                        this_device_carrier: Some(RelayLegCarrier::WebSocket),
                        remote_carrier: None,
                        last_response_age_ms: None,
                        latency: shaman_protocol::PathLatencyReading::AwaitingMeasurement,
                        loss: shaman_protocol::PathLossReading::Unavailable,
                        traffic_counters: None,
                        tailscale_match: None,
                    }),
                    backups: Vec::new(),
                    backup_evidence: BackupEvidence::Complete,
                    work_state: ConnectionWorkState::CarryingWork,
                    subscriptions: Vec::new(),
                    missing_evidence: Vec::new(),
                },
                LiveConnectionRecord {
                    connection_id: "conn-out-B".to_owned(),
                    correlation_id: None,
                    direction: ConnectionDirection::Outgoing,
                    peer_fingerprint: STUDIO_FP.to_owned(),
                    remote_alias: Some("Studio".to_owned()),
                    peer_id: None,
                    primary: Some(PathInstance::new(
                        "path-out-B-r1",
                        ServingPathKind::DirectQuic,
                    )),
                    backups: Vec::new(),
                    backup_evidence: BackupEvidence::Complete,
                    work_state: ConnectionWorkState::CarryingWork,
                    subscriptions: Vec::new(),
                    missing_evidence: Vec::new(),
                },
            ],
            remotes: vec![RemoteConnectivitySnapshot {
                remote: "Studio".to_owned(),
                history: after_live_entries,
                ..RemoteConnectivitySnapshot::default()
            }],
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    // Live graph and inspector updated immediately while history detail stayed selected!
    let live_inspector = collect_all_text(&rt, MAP_INSPECTOR_KEY);
    assert!(
        live_inspector.contains("conn-out-A · Local leg: WebSocket"),
        "live view must update while history event is selected: {live_inspector}"
    );
    assert!(rt.find(view::MAP_HISTORY_DETAIL_KEY).is_some());

    // Replace A with C and close A -> A stays selected showing "Connection ended", its permitted
    // history with "Replaced", and a link to inspect replacement C.
    history.record_event(
        "Studio",
        ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::Replaced)
            .with_connection_id("conn-out-A")
            .with_previous_path(Some(ServingPathKind::RelayQuic))
            .with_path(Some(ServingPathKind::DirectTcp))
            .with_replacement_connection_id("conn-out-C"),
        40_000,
    );
    history.record_event(
        "Studio",
        ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::Disconnected)
            .with_connection_id("conn-out-A")
            .with_path(Some(ServingPathKind::RelayQuic)),
        41_000,
    );
    let ended_entries = history.entries_for_remote("Studio", 45_000);
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 12,
            connections: vec![
                LiveConnectionRecord {
                    connection_id: "conn-out-B".to_owned(),
                    correlation_id: None,
                    direction: ConnectionDirection::Outgoing,
                    peer_fingerprint: STUDIO_FP.to_owned(),
                    remote_alias: Some("Studio".to_owned()),
                    peer_id: None,
                    primary: Some(PathInstance::new(
                        "path-out-B-r1",
                        ServingPathKind::DirectQuic,
                    )),
                    backups: Vec::new(),
                    backup_evidence: BackupEvidence::Complete,
                    work_state: ConnectionWorkState::CarryingWork,
                    subscriptions: Vec::new(),
                    missing_evidence: Vec::new(),
                },
                LiveConnectionRecord {
                    connection_id: "conn-out-C".to_owned(),
                    correlation_id: None,
                    direction: ConnectionDirection::Outgoing,
                    peer_fingerprint: STUDIO_FP.to_owned(),
                    remote_alias: Some("Studio".to_owned()),
                    peer_id: None,
                    primary: Some(PathInstance::new(
                        "path-out-C-h2",
                        ServingPathKind::DirectTcp,
                    )),
                    backups: Vec::new(),
                    backup_evidence: BackupEvidence::Complete,
                    work_state: ConnectionWorkState::CarryingWork,
                    subscriptions: Vec::new(),
                    missing_evidence: Vec::new(),
                },
            ],
            remotes: vec![RemoteConnectivitySnapshot {
                remote: "Studio".to_owned(),
                history: ended_entries,
                ..RemoteConnectivitySnapshot::default()
            }],
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        element(&rt, "network-map-connection-ended-status")
            .text
            .as_deref(),
        Some("Connection ended")
    );
    let ended_list = collect_all_text(&rt, view::MAP_RECENT_CHANGES_LIST_KEY);
    assert!(ended_list.contains("Replaced"), "{ended_list}");
    assert!(ended_list.contains("Disconnected"), "{ended_list}");

    // "Inspect replacement" is surfaced directly in the Connection ended summary with a neutral
    // label (no raw internal connection ID), even before clicking the Replaced row.
    let direct_rep = element(&rt, view::MAP_ENDED_INSPECT_REPLACEMENT_KEY);
    assert_eq!(direct_rep.label.as_deref(), Some("Inspect replacement"));

    // Selecting the Replaced event shows the explanation and a neutral "Inspect replacement" link.
    let replaced_seq = rt
        .state
        .network_map
        .snapshot
        .connection_history(
            STUDIO_FP,
            ConnectionDirection::Outgoing,
            "Studio",
            "conn-out-A",
        )
        .iter()
        .find(|e| e.title == "Replaced")
        .expect("Replaced event in A's ended timeline")
        .sequence;
    press(&mut rt, &view::inspector_history_event_key(replaced_seq));
    rt.frame(1.0 / 60.0);
    let detail_rep = element(&rt, &view::inspector_history_replacement_key("conn-out-C"));
    assert_eq!(detail_rep.label.as_deref(), Some("Inspect replacement"));
    press(&mut rt, view::MAP_ENDED_INSPECT_REPLACEMENT_KEY);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.network_map.in_place.as_ref().unwrap().selection,
        MapSelection::Connection {
            fingerprint: STUDIO_FP.to_owned(),
            direction: ConnectionDirection::Outgoing,
            pairing_key: "Studio".to_owned(),
            connection_id: "conn-out-C".to_owned(),
        }
    );

    // Failure/boundary case: empty timeline shows the canonical empty message when expanded.
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 13,
            connections: vec![LiveConnectionRecord {
                connection_id: "conn-out-C".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance::new(
                    "path-out-C-h2",
                    ServingPathKind::DirectTcp,
                )),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: Vec::new(),
                missing_evidence: Vec::new(),
            }],
            remotes: vec![RemoteConnectivitySnapshot {
                remote: "Studio".to_owned(),
                history: Vec::new(),
                ..RemoteConnectivitySnapshot::default()
            }],
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    press(&mut rt, view::MAP_RECENT_CHANGES_TOGGLE_KEY);
    rt.frame(1.0 / 60.0);
    let empty_inspector = collect_all_text(&rt, MAP_INSPECTOR_KEY);
    assert!(
        empty_inspector.contains(EMPTY_CONNECTIVITY_HISTORY_MESSAGE),
        "{empty_inspector}"
    );
}

#[test]
fn recent_changes_scene_renders_expanded_timeline_and_selected_detail() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "network-map-recent-changes");
    let list_text = collect_all_text(&rt, view::MAP_RECENT_CHANGES_LIST_KEY);
    assert!(list_text.contains("Connected"), "{list_text}");
    assert!(list_text.contains("Backup ready"), "{list_text}");
    assert!(list_text.contains("Path changed"), "{list_text}");
    assert!(list_text.contains("×2"), "{list_text}");
    let detail_text = collect_all_text(&rt, view::MAP_HISTORY_DETAIL_KEY);
    assert!(detail_text.contains("Carrier changed"), "{detail_text}");
    assert!(
        detail_text.contains("Graph continues showing live connectivity."),
        "{detail_text}"
    );
}

#[test]
fn connection_performance_shows_latency_ages_historical_expanded_rates_loss_and_isolation() {
    use shaman_protocol::{
        BackupEvidence, BackupPathObservation, BackupPathState, ConnectionDirection,
        ConnectionWorkState, LiveConnectionRecord, LocalConnectivitySnapshot, PathInstance,
        PathLatencyReading, PathLossReading, RelayLegCarrier, ServingPathKind,
        TransportByteCounters,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    let mut opened = Opening::new().open();
    let rt = &mut opened.rt;
    crate::testing::pose(rt, "network-map-connection-inspector");
    rt.frame(1.0 / 60.0);

    // 1. Primary QUIC connection A with measured latency, backup with measured latency,
    //    second backup awaiting measurement, 99 eligible sends (Insufficient traffic),
    //    and independent HTTP/2 connection B (Unavailable for latency, traffic, and loss).
    let conn_a = |path_id: &str,
                  kind: ServingPathKind,
                  latency: PathLatencyReading,
                  loss: PathLossReading,
                  counters: Option<TransportByteCounters>| LiveConnectionRecord {
        connection_id: "conn-out-A".to_owned(),
        correlation_id: None,
        direction: ConnectionDirection::Outgoing,
        peer_fingerprint: STUDIO_FP.to_owned(),
        remote_alias: Some("Studio".to_owned()),
        peer_id: None,
        primary: Some(PathInstance {
            path_id: path_id.to_owned(),
            kind,
            this_device_carrier: (kind == ServingPathKind::RelayQuic)
                .then_some(RelayLegCarrier::Udp),
            remote_carrier: None,
            last_response_age_ms: Some(5_000),
            latency,
            loss,
            traffic_counters: counters,
            tailscale_match: None,
        }),
        backups: vec![
            BackupPathObservation {
                path_id: "path-out-A-b1".to_owned(),
                kind: ServingPathKind::RelayQuic,
                this_device_carrier: Some(RelayLegCarrier::Udp),
                remote_carrier: None,
                state: BackupPathState::Ready,
                last_validation_age_ms: Some(14_000),
                latency: PathLatencyReading::Measured {
                    smoothed_ms: 42,
                    sample_age_ms: 14_000,
                },
            },
            BackupPathObservation {
                path_id: "path-out-A-b2".to_owned(),
                kind: ServingPathKind::DirectQuic,
                this_device_carrier: None,
                remote_carrier: None,
                state: BackupPathState::AwaitingValidation,
                last_validation_age_ms: None,
                latency: PathLatencyReading::AwaitingMeasurement,
            },
        ],
        backup_evidence: BackupEvidence::Complete,
        work_state: ConnectionWorkState::CarryingWork,
        subscriptions: Vec::new(),
        missing_evidence: Vec::new(),
    };
    let conn_b = LiveConnectionRecord {
        connection_id: "conn-out-B".to_owned(),
        correlation_id: None,
        direction: ConnectionDirection::Outgoing,
        peer_fingerprint: STUDIO_FP.to_owned(),
        remote_alias: Some("Studio".to_owned()),
        peer_id: None,
        primary: Some(PathInstance::new(
            "path-out-B-h2",
            ServingPathKind::DirectTcp,
        )),
        backups: Vec::new(),
        backup_evidence: BackupEvidence::Complete,
        work_state: ConnectionWorkState::Idle,
        subscriptions: Vec::new(),
        missing_evidence: Vec::new(),
    };

    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 30,
            connections: vec![
                conn_a(
                    "path-out-A-r1",
                    ServingPathKind::DirectQuic,
                    PathLatencyReading::Measured {
                        smoothed_ms: 24,
                        sample_age_ms: 5_000,
                    },
                    PathLossReading::from_quic_window(99, 0),
                    Some(TransportByteCounters {
                        bytes_sent: 10_000,
                        bytes_received: 20_000,
                        sampled_at_ms: 1_000,
                    }),
                ),
                conn_b.clone(),
            ],
            remotes: Vec::new(),
            incoming_history: Vec::new(),
            ..Default::default()
        });
        let snap = w.network_map.snapshot().clone();
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .select(
                MapSelection::Connection {
                    fingerprint: STUDIO_FP.to_owned(),
                    direction: ConnectionDirection::Outgoing,
                    pairing_key: "Studio".to_owned(),
                    connection_id: "conn-out-A".to_owned(),
                },
                &snap,
            );
    });
    rt.frame(1.0 / 60.0);

    // Primary and backup latencies are shown; expanded traffic/loss are hidden until expanded.
    let primary_lat = collect_all_text(rt, view::MAP_CONNECTION_PRIMARY_LATENCY_KEY);
    assert!(primary_lat.contains("24 ms · 5s ago"), "{primary_lat:?}");
    let b1_lat = collect_all_text(rt, &view::connection_backup_latency_key("path-out-A-b1"));
    assert!(b1_lat.contains("42 ms · 14s ago"), "{b1_lat:?}");
    let b2_lat = collect_all_text(rt, &view::connection_backup_latency_key("path-out-A-b2"));
    assert!(b2_lat.contains("Awaiting measurement"), "{b2_lat:?}");
    assert!(
        rt.find(view::MAP_CONNECTION_TRAFFIC_KEY).is_none(),
        "local traffic must stay inside expanded performance details"
    );
    assert!(
        rt.find(view::MAP_CONNECTION_LOSS_KEY).is_none(),
        "estimated loss must stay inside expanded performance details"
    );

    // 2. Expand performance details: first sample awaits valid interval; 99 sends -> Insufficient traffic.
    press(rt, view::MAP_CONNECTION_PERF_TOGGLE_KEY);
    rt.frame(1.0 / 60.0);
    let traffic1 = collect_all_text(rt, view::MAP_CONNECTION_TRAFFIC_KEY);
    assert!(traffic1.contains("Awaiting measurement"), "{traffic1:?}");
    let loss99 = collect_all_text(rt, view::MAP_CONNECTION_LOSS_KEY);
    assert!(loss99.contains("Insufficient traffic"), "{loss99:?}");
    assert!(
        !loss99.contains("0.0%"),
        "99 sends must not display 0%: {loss99:?}"
    );

    // 3. Inter-poll SSE arrival: land sample with server-side sampled_at_ms = 3_000 (exact 2.0 s
    //    server delta) WITHOUT advancing UI poll clock -> must compute exact 2000 B/s (~2.0 KiB/s)
    //    tx and 1000 B/s rx from server-side sampled_at_ms, not UI poll clock.
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 31,
            connections: vec![
                conn_a(
                    "path-out-A-r1",
                    ServingPathKind::DirectQuic,
                    PathLatencyReading::Measured {
                        smoothed_ms: 24,
                        sample_age_ms: 5_000,
                    },
                    PathLossReading::from_quic_window(100, 0),
                    Some(TransportByteCounters {
                        bytes_sent: 14_000,
                        bytes_received: 22_000,
                        sampled_at_ms: 3_000,
                    }),
                ),
                conn_b.clone(),
            ],
            remotes: Vec::new(),
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    let traffic2 = collect_all_text(rt, view::MAP_CONNECTION_TRAFFIC_KEY);
    assert!(
        traffic2.contains("2.0 KiB/s") && traffic2.contains("1000 B/s"),
        "expected exact rates from server-side 2.0 s sampled_at_ms delta, got {traffic2:?}"
    );
    let loss100 = collect_all_text(rt, view::MAP_CONNECTION_LOSS_KEY);
    assert!(
        loss100.contains("0.0% (0/100 packets · 30s)"),
        "100 eligible sends with 0 losses must show measured 0.0%: {loss100:?}"
    );

    // 4. Counter reset (bytes decrease) cleanly returns traffic to Awaiting measurement.
    rt.frame(1.0);
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 32,
            connections: vec![
                conn_a(
                    "path-out-A-r1",
                    ServingPathKind::DirectQuic,
                    PathLatencyReading::Measured {
                        smoothed_ms: 24,
                        sample_age_ms: 5_000,
                    },
                    PathLossReading::from_quic_window(100, 3),
                    Some(TransportByteCounters {
                        bytes_sent: 500,
                        bytes_received: 22_500,
                        sampled_at_ms: 4_000,
                    }),
                ),
                conn_b.clone(),
            ],
            remotes: Vec::new(),
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(
        collect_all_text(rt, view::MAP_CONNECTION_TRAFFIC_KEY).contains("Awaiting measurement"),
        "counter reset must return traffic rate to Awaiting measurement"
    );
    assert!(
        collect_all_text(rt, view::MAP_CONNECTION_LOSS_KEY).contains("3.0% (3/100 packets · 30s)")
    );

    // 5. Advance 26 s without a fresh sample (total sample age 31 s >= 30 s) ->
    //    primary and backup readings become historical ("last measured ...").
    rt.update(|w, _| {
        w.timings.network_map_stream_stale = std::time::Duration::from_secs(120);
        w.timings.network_map_refresh = std::time::Duration::from_secs(120);
    });
    rt.frame(26.0);
    let hist_primary = collect_all_text(rt, view::MAP_CONNECTION_PRIMARY_LATENCY_KEY);
    assert!(
        hist_primary.contains("24 ms · last measured 31s ago"),
        "latency >30s must be marked historical: {hist_primary:?}"
    );
    let hist_backup = collect_all_text(rt, &view::connection_backup_latency_key("path-out-A-b1"));
    assert!(
        hist_backup.contains("42 ms · last measured 40s ago"),
        "backup latency >30s must be marked historical: {hist_backup:?}"
    );

    // 6. Independent HTTP/2 connection B stays Unavailable for latency, traffic, and loss.
    rt.update(|w, _| {
        let snap = w.network_map.snapshot().clone();
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .select(
                MapSelection::Connection {
                    fingerprint: STUDIO_FP.to_owned(),
                    direction: ConnectionDirection::Outgoing,
                    pairing_key: "Studio".to_owned(),
                    connection_id: "conn-out-B".to_owned(),
                },
                &snap,
            );
    });
    rt.frame(1.0 / 60.0);
    assert!(collect_all_text(rt, view::MAP_CONNECTION_PRIMARY_LATENCY_KEY).contains("Unavailable"));
    assert!(collect_all_text(rt, view::MAP_CONNECTION_TRAFFIC_KEY).contains("Unavailable"));
    assert!(collect_all_text(rt, view::MAP_CONNECTION_LOSS_KEY).contains("Unavailable"));
}

#[test]
fn shared_performance_sampler_runs_once_across_two_windows_and_stops_when_hidden() {
    let mut opened = Opening::new().open();
    let rt = &mut opened.rt;
    let mut asks = running(rt);
    crate::testing::pose(rt, "network-map-connection-inspector");
    rt.update(|w, _| {
        w.timings.network_map_refresh = std::time::Duration::from_secs(1);
        w.timings.network_map_stream_stale = std::time::Duration::from_secs(60);
    });
    rt.frame(1.0 / 60.0);

    // Open a second detached network map window alongside the in-place map.
    rt.update(|w, tx| {
        w.open_network_map_window(&MapTarget::InPlace, tx);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.network_map.detached_keys().len(), 1);
    let _ = asked(&mut asks); // drain initial open asks

    // Advance 1.0 s with TWO map windows open: must issue exactly ONE shared passive refresh.
    rt.frame(1.0);
    let refresh_count = asked(&mut asks)
        .into_iter()
        .filter(|ask| {
            matches!(
                ask,
                crate::run::Ask::Own(
                    crate::run::own::OwnRequest::ReadPassiveServingDiagnostics { .. }
                )
            )
        })
        .count();
    assert_eq!(
        refresh_count, 1,
        "two open map windows must share one 1s passive sampler"
    );

    // Hide the main window while detached window stays visible: sampling continues once/sec.
    let detached_key = rt.state.network_map.detached_keys().pop().unwrap();
    rt.set_live_visible(false);
    rt.frame(1.0);
    let detached_only_refreshes = asked(&mut asks)
        .into_iter()
        .filter(|ask| {
            matches!(
                ask,
                crate::run::Ask::Own(
                    crate::run::own::OwnRequest::ReadPassiveServingDiagnostics { .. }
                )
            )
        })
        .count();
    assert_eq!(
        detached_only_refreshes, 1,
        "visible detached window must keep shared 1s sampling active while main window is hidden"
    );

    // Hide the detached window too (WITHOUT closing either window): routine sampling must stop
    // completely and traffic rate baselines must be invalidated.
    rt.update(|w, _| {
        w.set_detached_network_map_visible(&detached_key, false);
    });
    let _ = asked(&mut asks);
    rt.frame(1.0);
    rt.frame(1.0);
    rt.frame(1.0);
    let hidden_refreshes = asked(&mut asks)
        .into_iter()
        .filter(|ask| {
            matches!(
                ask,
                crate::run::Ask::Own(
                    crate::run::own::OwnRequest::ReadPassiveServingDiagnostics { .. }
                )
            )
        })
        .count();
    assert_eq!(
        hidden_refreshes, 0,
        "routine 1s sampling must stop when both in-place and detached map windows are hidden"
    );

    // Show the main window again: routine 1s sampling resumes cleanly.
    rt.set_live_visible(true);
    rt.frame(1.0 / 60.0);
    let _ = asked(&mut asks);
    rt.frame(1.0);
    let resumed_refreshes = asked(&mut asks)
        .into_iter()
        .filter(|ask| {
            matches!(
                ask,
                crate::run::Ask::Own(
                    crate::run::own::OwnRequest::ReadPassiveServingDiagnostics { .. }
                )
            )
        })
        .count();
    assert_eq!(
        resumed_refreshes, 1,
        "routine 1s sampling must resume cleanly when a map window becomes visible again"
    );
}

#[test]
fn remote_connection_follows_promotion_distinguishes_replacement_and_surfaces_stale_and_delayed() {
    use crate::testing::pose;
    use shaman_protocol::{
        DisclosedBackupEvidence, DisclosedBackupPath, DisclosedBackupState, DisclosedConnection,
        DisclosedConnectionState, DisclosedConnectivity, DisclosedDirection, DisclosedPath,
        DisclosedPathKind, DisclosedRelationship, DisclosedRelayLegCarrier,
        RemoteNetworkTopologySnapshot, RemoteTopologyReport, ReporterCoverage,
        ReporterCoverageState,
    };

    const STUDIO_FP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const IPHONE_FP: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "network-map-remote-handoff");
    rt.frame(1.0 / 60.0);

    // Scene poses a promoted remote connection with delayed Studio coverage and stale Mini coverage.
    let coverage_text = collect_all_text(&rt, super::view::MAP_COVERAGE_BANNER_KEY);
    assert!(
        coverage_text.contains("Reporting · updates delayed"),
        "delayed reporter must be surfaced in coverage: {coverage_text}"
    );
    assert!(
        coverage_text.contains("Stale · waiting for fresh report"),
        "stale reporter must be surfaced in coverage: {coverage_text}"
    );
    let inspector_text = collect_all_text(&rt, MAP_INSPECTOR_KEY);
    assert!(inspector_text.contains("remote-conn-1"));
    assert!(inspector_text.contains("Relay · QUIC"));

    // 1. Start with Direct QUIC primary + ready Relay QUIC backup on conn-A, and select conn-A.
    let rev10 = RemoteNetworkTopologySnapshot {
        server_epoch: 1,
        revision: 10,
        coverage: vec![ReporterCoverage {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            state: ReporterCoverageState::Reporting,
            disclosed_relationship_count: 1,
            stale: false,
            delayed: false,
            last_progress_age_ms: Some(10),
            expires_in_ms: None,
        }],
        reports: vec![RemoteTopologyReport {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            stale: false,
            delayed: false,
            last_progress_age_ms: Some(10),
            relationships: vec![DisclosedRelationship {
                direction: DisclosedDirection::Incoming,
                peer_fingerprint: IPHONE_FP.to_owned(),
                peer_name: "iPhone".to_owned(),
                connectivity: DisclosedConnectivity::Connected,
                connections: vec![DisclosedConnection {
                    connection_id: "conn-A".to_owned(),
                    correlation_id: None,
                    state: DisclosedConnectionState::Active,
                    primary: Some(DisclosedPath {
                        path_id: "direct-1".to_owned(),
                        kind: DisclosedPathKind::DirectQuic,
                        reporter_leg_carrier: None,
                        peer_leg_carrier: None,
                        latency: None,
                    }),
                    backups: vec![DisclosedBackupPath {
                        path_id: "relay-1".to_owned(),
                        kind: DisclosedPathKind::RelayQuic,
                        reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
                        peer_leg_carrier: None,
                        state: DisclosedBackupState::Ready,
                        latency: None,
                    }],
                    backup_evidence: DisclosedBackupEvidence::Complete,
                    detail_ref: None,
                }],
                recent_changes: Vec::new(),
                history_truncated: false,
            }],
            history_gap: false,
        }],
    };
    rt.update(|w, _| {
        w.land_remote_topology_snapshot(rev10);
        let snap = w.network_map.snapshot().clone();
        let map = w.network_map.window_mut(&MapTarget::InPlace).unwrap();
        map.select(
            MapSelection::ReportedConnection {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                direction: DisclosedDirection::Incoming,
                peer_fingerprint: IPHONE_FP.to_owned(),
                connection_id: "conn-A".to_owned(),
            },
            &snap,
        );
    });
    rt.frame(1.0 / 60.0);

    // 2. Atomic promotion: relay-1 moves from backup to primary on the SAME conn-A.
    //    Selection MUST remain on conn-A with Relay · QUIC primary and No backup.
    let rev11 = RemoteNetworkTopologySnapshot {
        server_epoch: 1,
        revision: 11,
        coverage: vec![ReporterCoverage {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            state: ReporterCoverageState::Reporting,
            disclosed_relationship_count: 1,
            stale: false,
            delayed: false,
            last_progress_age_ms: Some(15),
            expires_in_ms: None,
        }],
        reports: vec![RemoteTopologyReport {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            stale: false,
            delayed: false,
            last_progress_age_ms: Some(15),
            relationships: vec![DisclosedRelationship {
                direction: DisclosedDirection::Incoming,
                peer_fingerprint: IPHONE_FP.to_owned(),
                peer_name: "iPhone".to_owned(),
                connectivity: DisclosedConnectivity::Connected,
                connections: vec![DisclosedConnection {
                    connection_id: "conn-A".to_owned(),
                    correlation_id: None,
                    state: DisclosedConnectionState::Active,
                    primary: Some(DisclosedPath {
                        path_id: "relay-1".to_owned(),
                        kind: DisclosedPathKind::RelayQuic,
                        reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
                        peer_leg_carrier: None,
                        latency: None,
                    }),
                    backups: Vec::new(),
                    backup_evidence: DisclosedBackupEvidence::Complete,
                    detail_ref: None,
                }],
                recent_changes: Vec::new(),
                history_truncated: false,
            }],
            history_gap: false,
        }],
    };
    rt.update(|w, _| w.land_remote_topology_snapshot(rev11));
    rt.frame(1.0 / 60.0);
    {
        let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
        assert_eq!(
            map.selection,
            MapSelection::ReportedConnection {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                direction: DisclosedDirection::Incoming,
                peer_fingerprint: IPHONE_FP.to_owned(),
                connection_id: "conn-A".to_owned(),
            },
            "promotion on same connection_id must preserve selection"
        );
    }
    let after_promotion = collect_all_text(&rt, MAP_INSPECTOR_KEY);
    assert!(after_promotion.contains("Relay · QUIC"));
    assert!(after_promotion.contains("No backup"));

    // 3. Replacement: conn-A closes and a fresh HTTP/2 connection conn-B opens.
    //    Selection MUST NOT silently jump onto conn-B; it falls back to the
    //    parent reported relationship with an ended notice.
    let rev12 = RemoteNetworkTopologySnapshot {
        server_epoch: 1,
        revision: 12,
        coverage: vec![ReporterCoverage {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            state: ReporterCoverageState::Reporting,
            disclosed_relationship_count: 1,
            stale: false,
            delayed: false,
            last_progress_age_ms: Some(20),
            expires_in_ms: None,
        }],
        reports: vec![RemoteTopologyReport {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            stale: false,
            delayed: false,
            last_progress_age_ms: Some(20),
            relationships: vec![DisclosedRelationship {
                direction: DisclosedDirection::Incoming,
                peer_fingerprint: IPHONE_FP.to_owned(),
                peer_name: "iPhone".to_owned(),
                connectivity: DisclosedConnectivity::Connected,
                connections: vec![DisclosedConnection {
                    connection_id: "conn-B".to_owned(),
                    correlation_id: None,
                    state: DisclosedConnectionState::Active,
                    primary: Some(DisclosedPath {
                        path_id: "h2-1".to_owned(),
                        kind: DisclosedPathKind::RelayHttp2WebSocket,
                        reporter_leg_carrier: None,
                        peer_leg_carrier: None,
                        latency: None,
                    }),
                    backups: Vec::new(),
                    backup_evidence: DisclosedBackupEvidence::Incomplete,
                    detail_ref: None,
                }],
                recent_changes: Vec::new(),
                history_truncated: false,
            }],
            history_gap: false,
        }],
    };
    rt.update(|w, _| w.land_remote_topology_snapshot(rev12));
    rt.frame(1.0 / 60.0);
    {
        let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
        assert_eq!(
            map.selection,
            MapSelection::ReportedRelationship {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                direction: DisclosedDirection::Incoming,
                peer_fingerprint: IPHONE_FP.to_owned(),
            },
            "replacement connection must not hijack old connection selection"
        );
        assert!(
            map.notice.as_deref().is_some_and(|n| n.contains("ended")),
            "notice should state that the selected remote connection ended"
        );
    }

    // 4. Reporter becomes stale -> live connection claims are withdrawn while
    //    the relationship remains visible as Stale (never declaring iPhone disconnected).
    let rev13 = RemoteNetworkTopologySnapshot {
        server_epoch: 1,
        revision: 13,
        coverage: vec![ReporterCoverage {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            state: ReporterCoverageState::Stale,
            disclosed_relationship_count: 1,
            stale: true,
            delayed: false,
            last_progress_age_ms: Some(31_000),
            expires_in_ms: Some(29_000),
        }],
        reports: vec![RemoteTopologyReport {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            stale: true,
            delayed: false,
            last_progress_age_ms: Some(31_000),
            relationships: vec![DisclosedRelationship {
                direction: DisclosedDirection::Incoming,
                peer_fingerprint: IPHONE_FP.to_owned(),
                peer_name: "iPhone".to_owned(),
                connectivity: DisclosedConnectivity::Connected,
                connections: Vec::new(),
                recent_changes: Vec::new(),
                history_truncated: false,
            }],
            history_gap: false,
        }],
    };
    rt.update(|w, _| w.land_remote_topology_snapshot(rev13));
    rt.frame(1.0 / 60.0);
    let stale_inspector = collect_all_text(&rt, MAP_INSPECTOR_KEY);
    assert!(stale_inspector.contains("Stale"));
    assert!(
        stale_inspector.contains("does not prove remote machines disconnected"),
        "stale inspector must explain that losing a reporter does not prove disconnection: {stale_inspector}"
    );
    assert!(
        !stale_inspector.contains("conn-B"),
        "stale report must withdraw live connection claims"
    );
}

#[test]
fn evidence_inspector_separates_offered_ways_attempts_stale_checks_access_recovery_and_limitations()
{
    let opened = Opening::new().open();
    let mut rt = opened.rt;
    crate::testing::pose(&mut rt, "network-map-evidence-inspector");

    let inspector_text = collect_all_text(&rt, view::MAP_INSPECTOR_KEY);
    // Live path, access, offered ways, attempts, stale check, recovery, and evidence limitations
    // are each rendered in their own separated sections.
    assert!(
        inspector_text.contains("Relay · QUIC"),
        "live path must be shown: {inspector_text}"
    );
    assert!(
        inspector_text.contains("Access"),
        "access standing must be shown: {inspector_text}"
    );

    let offered_text = collect_all_text(&rt, view::MAP_OFFERED_WAYS_KEY);
    assert!(
        offered_text.contains("Offered ways (not live paths)"),
        "offered ways must be clearly separated: {offered_text}"
    );
    assert!(
        offered_text.contains("Addresses and technical hostnames are hidden until revealed."),
        "offered ways must explain hidden details: {offered_text}"
    );
    // Permitted technical details MUST remain hidden before explicit reveal.
    for hidden in ["192.168.1.40", "studio.local", "en0"] {
        assert!(
            !inspector_text.contains(hidden),
            "technical detail {hidden:?} must stay hidden before reveal:\n{inspector_text}"
        );
    }

    let attempts_text = collect_all_text(&rt, view::MAP_ATTEMPTS_KEY);
    assert!(
        attempts_text.contains("Direct QUIC attempt"),
        "attempts must be shown separately: {attempts_text}"
    );

    let check_text = collect_all_text(&rt, view::MAP_EXPLICIT_CHECK_KEY);
    assert!(
        check_text.contains("Stale check"),
        "45s-old check must be marked stale: {check_text}"
    );
    assert!(
        check_text.contains("45s ago"),
        "stale check must show age: {check_text}"
    );

    let recovery_text = collect_all_text(&rt, view::MAP_RECOVERY_KEY);
    assert!(
        recovery_text.contains("UDP didn't answer"),
        "recovery/fallback evidence must be shown separately: {recovery_text}"
    );

    let limitations_text = collect_all_text(&rt, view::MAP_EVIDENCE_LIMITATIONS_KEY);
    assert!(
        limitations_text.contains("Backup evidence is incomplete on this connection."),
        "incomplete backup evidence must be explained: {limitations_text}"
    );
    assert!(
        limitations_text.contains("Remote relay carrier unknown"),
        "missing evidence must be explained: {limitations_text}"
    );
}

#[test]
fn reveal_technical_details_on_demand_and_release_on_leaving_inspection() {
    let opened = Opening::new().open();
    let mut rt = opened.rt;
    crate::testing::pose(&mut rt, "network-map-evidence-inspector");

    // 1. Before reveal: no revealed panel, no IP/hostname/interface in inspector.
    assert!(rt.find(view::MAP_NETWORK_DETAILS_PANEL_KEY).is_none());
    assert!(
        !rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .network_details_revealed()
    );

    // 2. Press "Show network details": permitted addresses, hostnames, and interfaces appear.
    press(&mut rt, view::MAP_NETWORK_DETAILS_TOGGLE_KEY);
    let revealed_text = collect_all_text(&rt, view::MAP_NETWORK_DETAILS_PANEL_KEY);
    assert!(
        revealed_text.contains("192.168.1.40:7443") || revealed_text.contains("studio.local"),
        "permitted offered ways must appear on reveal: {revealed_text}"
    );
    assert!(
        revealed_text.contains("en0"),
        "permitted receiving interface must appear on reveal: {revealed_text}"
    );
    assert!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .revealed_details
            .is_some()
    );

    // 3a. Leaving inspection via window switch (focus lost) hides and releases details immediately.
    rt.window_focus(false);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .revealed_details
            .is_none(),
        "window focus loss must hide and release revealed technical details"
    );
    assert!(rt.find(view::MAP_NETWORK_DETAILS_PANEL_KEY).is_none());

    // 3b. Reveal again, then leave inspection via selection change -> released immediately.
    rt.window_focus(true);
    rt.frame(1.0 / 60.0);
    press(&mut rt, view::MAP_NETWORK_DETAILS_TOGGLE_KEY);
    assert!(rt.find(view::MAP_NETWORK_DETAILS_PANEL_KEY).is_some());

    rt.update(|w, _| {
        let snap = w.network_map.snapshot().clone();
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .select(MapSelection::ThisMachine, &snap);
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .revealed_details
            .is_none(),
        "selection change must hide and release revealed technical details"
    );

    // 3c. Re-select connection, reveal, then close inspector -> released immediately.
    crate::testing::pose(&mut rt, "network-map-evidence-revealed");
    assert!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .revealed_details
            .is_some()
    );
    rt.update(|w, _| {
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .set_inspector_open(false);
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .revealed_details
            .is_none(),
        "closing inspector must hide and release revealed technical details"
    );

    // 3d. Re-pose revealed, then close map -> released and fresh open starts unrevealed.
    crate::testing::pose(&mut rt, "network-map-evidence-revealed");
    rt.update(|w, tx| {
        w.close_network_map(tx);
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.network_map.is_open_in_place());
    rt.update(|w, tx| {
        w.open_network_map(tx);
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .revealed_details
            .is_none(),
        "reopening map must start with technical details hidden"
    );
}

#[test]
fn explicit_connectivity_check_outgoing_only_coalesces_and_never_becomes_live_path() {
    let fp = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let remote = make_remote(
        "Studio",
        fp,
        RemoteStatus::Available,
        Some(PeerGrantPreset::Full.grant()),
    );
    let peer = make_peer(
        "peer-studio-in",
        "Studio",
        fp,
        false,
        Vec::new(),
        PeerGrantPreset::Full.grant(),
    );
    let (mut rt, mut asks) = attach_with_pairings(vec![remote], vec![peer]);
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 1,
            connections: Vec::new(),
            remotes: Vec::new(),
            incoming_history: Vec::new(),
            ..Default::default()
        });
        w.pose_network_map(
            MapSelection::Outgoing {
                fingerprint: fp.to_owned(),
                alias: "Studio".to_owned(),
            },
            MapPresentation::Graph,
        );
    });
    rt.frame(1.0 / 60.0);
    let _ = asked(&mut asks);

    // 1. Outgoing pairing offers explicit Check connectivity and coalesces concurrent requests.
    assert!(rt.find(view::MAP_CHECK_CONNECTIVITY_KEY).is_some());
    press(&mut rt, view::MAP_CHECK_CONNECTIVITY_KEY);
    // Second concurrent attempt while first check is in flight MUST coalesce.
    rt.update(|w, _| {
        w.check_remote_connectivity("Studio");
    });
    rt.frame(1.0 / 60.0);
    let check_asks: Vec<_> = asked(&mut asks)
        .into_iter()
        .filter(|ask| {
            matches!(
                ask,
                crate::run::Ask::Own(crate::run::own::OwnRequest::CheckRemoteConnectivity { .. })
            )
        })
        .collect();
    assert_eq!(
        check_asks.len(),
        1,
        "concurrent Check connectivity requests for the same outgoing pairing must coalesce"
    );
    let checking_text = collect_all_text(&rt, view::MAP_EXPLICIT_CHECK_KEY);
    assert!(
        checking_text.contains("Checking connectivity"),
        "in-flight check must be shown: {checking_text}"
    );

    // 2. Successful check NEVER turns into a live path.
    rt.update(|w, _| {
        w.land_remote_connectivity_checked(
            "Studio".to_owned(),
            Ok(shaman_protocol::RemoteHealth {
                protocol_version: Some(shaman_protocol::PROTOCOL_VERSION),
                status: RemoteStatus::Available,
                unreachable: None,
                host: None,
                wrong_pin: false,
            }),
        );
    });
    rt.frame(1.0 / 60.0);
    let out = rt
        .state
        .network_map
        .snapshot()
        .outgoing(fp, "Studio")
        .expect("outgoing pairing present");
    assert!(
        out.connections.is_empty(),
        "successful connectivity check must NEVER turn into a live connection"
    );
    assert!(
        matches!(out.connectivity, OutgoingConnectivity::Idle),
        "successful connectivity check must leave idle pairing idle, got {:?}",
        out.connectivity
    );
    let fresh_check_text = collect_all_text(&rt, view::MAP_EXPLICIT_CHECK_KEY);
    assert!(
        fresh_check_text.contains("Reachable")
            && fresh_check_text.contains("does not establish a live path"),
        "fresh check must say Reachable without claiming a live path: {fresh_check_text}"
    );

    // 3. Failure case: raw error with IP and token MUST NOT appear in inspector.
    rt.update(|w, _| {
        w.check_remote_connectivity("Studio");
        w.land_remote_connectivity_checked(
            "Studio".to_owned(),
            Err(crate::run::own::ProviderFailure {
                kind: None,
                message: "TLS dial failed to 192.168.1.40:7443 bearer=sk-secret-raw-err".to_owned(),
            }),
        );
    });
    rt.frame(1.0 / 60.0);
    let failed_text = collect_all_text(&rt, view::MAP_EXPLICIT_CHECK_KEY);
    assert!(
        failed_text.contains("Check failed"),
        "failed check must use typed category: {failed_text}"
    );
    for raw in ["TLS dial failed", "192.168.1.40", "sk-secret-raw-err"] {
        assert!(
            !failed_text.contains(raw),
            "raw error text {raw:?} must not leak into inspector: {failed_text}"
        );
    }

    // 4. Incoming pairing MUST NOT offer Check connectivity.
    rt.update(|w, _| {
        let snap = w.network_map.snapshot().clone();
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .select(
                MapSelection::Incoming {
                    fingerprint: fp.to_owned(),
                    peer_id: "peer-studio-in".to_owned(),
                },
                &snap,
            );
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find(view::MAP_CHECK_CONNECTIVITY_KEY).is_none(),
        "incoming pairings must NOT offer Check connectivity"
    );
    let incoming_limits = collect_all_text(&rt, view::MAP_EVIDENCE_LIMITATIONS_KEY);
    assert!(
        incoming_limits.contains("only available for this machine's outgoing pairings"),
        "incoming pairing must explain why explicit check is unavailable: {incoming_limits}"
    );

    // 5. Discovered (reported-only) machine MUST NOT offer Check connectivity.
    crate::testing::pose(&mut rt, "network-map-discovered-inspector");
    assert!(
        rt.find(view::MAP_CHECK_CONNECTIVITY_KEY).is_none(),
        "reported-only machines must NOT offer Check connectivity"
    );
}

#[test]
fn copy_diagnostics_uses_redacted_allowlist_even_after_reveal() {
    let opened = Opening::new().open();
    let mut rt = opened.rt;
    let copied_log = opened.recorded.copied;

    // Pose the revealed scene where IP, hostname, and interface name ARE visible on screen.
    crate::testing::pose(&mut rt, "network-map-evidence-revealed");
    let revealed_panel = collect_all_text(&rt, view::MAP_NETWORK_DETAILS_PANEL_KEY);
    assert!(
        revealed_panel.contains("en0"),
        "precondition: interface name is revealed in inspector: {revealed_panel}"
    );

    // Press "Copy diagnostics" while technical details are revealed.
    press(&mut rt, view::MAP_COPY_DIAGNOSTICS_KEY);
    let copied = copied_log
        .borrow()
        .last()
        .cloned()
        .expect("Copy diagnostics must write to clipboard");

    // Allowlisted diagnostic fields MUST be present.
    assert!(
        copied.contains("Shaman network diagnostics (redacted)"),
        "{copied}"
    );
    assert!(copied.contains("Relay · QUIC"), "{copied}");
    assert!(copied.contains("26 ms"), "{copied}");
    assert!(copied.contains("0.5%"), "{copied}");
    assert!(copied.contains("Local leg: UDP"), "{copied}");
    assert!(copied.contains("Far leg: WebSocket"), "{copied}");
    assert!(copied.contains("Connection conn-1 (live)"), "{copied}");
    assert!(copied.contains("Stale check"), "{copied}");
    assert!(copied.contains("UDP didn't answer"), "{copied}");
    assert!(copied.contains("Direct attempt"), "{copied}");
    assert!(copied.contains("remote-1 · conn-1 · Fallback"), "{copied}");

    // Forbidden identifiers, rates, credentials, and raw errors MUST NOT appear
    // even though technical details were revealed on screen!
    for forbidden in [
        "Studio",
        "aaaa1111",
        "192.168.1.40",
        "7443",
        "relay.shaman.example",
        "en0",
        "conn-out-1",
        "path-out-evidence-1",
        "B/s",
        "KiB/s",
    ] {
        assert!(
            !copied.contains(forbidden),
            "Copy diagnostics leaked forbidden token {forbidden:?} after reveal:\n{copied}"
        );
    }
}

#[test]
fn discovery_group_hides_raw_interface_name_and_index_until_revealed() {
    let opened = Opening::new().open();
    let mut rt = opened.rt;
    crate::testing::pose(&mut rt, "network-map-discovery");

    // 1. Default unrevealed state: raw OS interface names (`en0`, `en1`) and indexes (`index 4`)
    //    must NOT appear in the graph strip, list cards, or discovery-group inspector.
    let strip_text = collect_all_text(&rt, view::MAP_DISCOVERY_GROUPS_KEY);
    let inspector_text = collect_all_text(&rt, view::MAP_INSPECTOR_KEY);
    for hidden in ["en0", "en1", "index 4", "index 9"] {
        assert!(
            !strip_text.contains(hidden),
            "raw interface detail {hidden:?} must not appear in graph strip:\n{strip_text}"
        );
        assert!(
            !inspector_text.contains(hidden),
            "raw interface detail {hidden:?} must not appear in inspector before reveal:\n{inspector_text}"
        );
    }
    assert!(
        inspector_text.contains("Interface names and indexes are hidden until revealed."),
        "inspector must explain hidden interface details: {inspector_text}"
    );

    // 2. Also verify a discovery group with NO description/Wi-Fi falls back to "Local network 1",
    //    never raw OS interface name `eth0`.
    let fallback_group = shaman_protocol::LocalDiscoveryInterfaceGroup {
        interface_index: 17,
        interface_name: "eth0".to_owned(),
        interface_kind: LocalDiscoveryInterfaceKind::PhysicalEthernet,
        interface_description: None,
        wifi_name: None,
        browse_generation: 2,
        continuity_generation: 1,
        freshest_age_ms: 2_000,
        associations: vec![LocalDiscoveryAssociation {
            fingerprint: STUDIO_FP.to_owned(),
            remote_name: "Studio".to_owned(),
            age_ms: 2_000,
            expires_in_ms: 58_000,
        }],
    };
    rt.update(|w, _| {
        w.settings
            .serving
            .set_local_discovery_for_test(LocalDiscoverySnapshot {
                standing: LocalDiscoveryStanding::Active,
                browse_generation: 2,
                groups: vec![fallback_group],
                ..LocalDiscoverySnapshot::default()
            });
        w.reconcile_network_map();
        let snap = w.network_map.snapshot().clone();
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .select(
                MapSelection::DiscoveryGroup {
                    group_id: "lan:1:17".to_owned(),
                },
                &snap,
            );
    });
    rt.frame(1.0 / 60.0);
    let fallback_inspector = collect_all_text(&rt, view::MAP_INSPECTOR_KEY);
    assert!(
        fallback_inspector.contains("Local network 1"),
        "missing description must use safe fallback label: {fallback_inspector}"
    );
    assert!(
        !fallback_inspector.contains("eth0") && !fallback_inspector.contains("index 17"),
        "raw eth0/index 17 must stay hidden before reveal: {fallback_inspector}"
    );

    // 3. Press "Show network details": raw interface name and index appear on demand.
    press(&mut rt, view::MAP_NETWORK_DETAILS_TOGGLE_KEY);
    let revealed_text = collect_all_text(&rt, view::MAP_NETWORK_DETAILS_PANEL_KEY);
    assert!(
        revealed_text.contains("eth0") && revealed_text.contains("index 17"),
        "revealed discovery group must show interface name and index: {revealed_text}"
    );

    // 4. Leaving inspection (focus lost) hides and releases them again.
    rt.window_focus(false);
    rt.frame(1.0 / 60.0);
    assert!(rt.find(view::MAP_NETWORK_DETAILS_PANEL_KEY).is_none());
}

#[test]
fn cached_explicit_check_invalidates_on_wake_roam_and_stale_stream_reports_unavailable() {
    let opened = Opening::new().open();
    let mut rt = opened.rt;
    let copied_log = opened.recorded.copied;
    let _asks = running(&mut rt);

    let remote = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(PeerGrantPreset::Full.grant()),
    );
    land(
        &mut rt,
        server(ManagedEvent::OwnFingerprint(OWN_FP.to_owned())),
    );
    land(&mut rt, server(ManagedEvent::Remotes(vec![remote])));
    land(&mut rt, server(ManagedEvent::Peers(Vec::new())));
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 1,
            connections: Vec::new(),
            remotes: vec![RemoteConnectivitySnapshot {
                remote: "Studio".to_owned(),
                way_checks: Vec::new(),
                last_check_age_ms: None,
                ..Default::default()
            }],
            incoming_history: Vec::new(),
            ..Default::default()
        });
        w.pose_network_map(
            MapSelection::Outgoing {
                fingerprint: STUDIO_FP.to_owned(),
                alias: "Studio".to_owned(),
            },
            MapPresentation::Graph,
        );
    });
    rt.frame(1.0 / 60.0);

    // 1a. Timed-out / failed check followed by a post-check snapshot with `last_check_age_ms: None`
    //     (server never recorded `Some`) MUST keep displaying "Check timed out".
    rt.update(|w, _| {
        w.check_remote_connectivity("Studio");
        w.land_remote_connectivity_checked(
            "Studio".to_owned(),
            Err(crate::run::own::ProviderFailure {
                kind: None,
                message: "connectivity check timed out after 10s".to_owned(),
            }),
        );
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 2,
            connections: Vec::new(),
            remotes: vec![RemoteConnectivitySnapshot {
                remote: "Studio".to_owned(),
                way_checks: Vec::new(),
                last_check_age_ms: None,
                ..Default::default()
            }],
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    let timed_out_check = collect_all_text(&rt, view::MAP_EXPLICIT_CHECK_KEY);
    assert!(
        timed_out_check.contains("Check timed out"),
        "timed-out check must survive post-check None snapshot: {timed_out_check}"
    );

    // 1b. Complete a successful check whose post-check server snapshot records
    //     `last_check_age_ms: Some(1_000)` -> inspector shows "Reachable".
    rt.update(|w, _| {
        w.check_remote_connectivity("Studio");
        w.land_remote_connectivity_checked(
            "Studio".to_owned(),
            Ok(shaman_protocol::RemoteHealth {
                protocol_version: Some(shaman_protocol::PROTOCOL_VERSION),
                status: RemoteStatus::Available,
                unreachable: None,
                host: None,
                wrong_pin: false,
            }),
        );
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 3,
            connections: Vec::new(),
            remotes: vec![RemoteConnectivitySnapshot {
                remote: "Studio".to_owned(),
                way_checks: Vec::new(),
                last_check_age_ms: Some(1_000),
                ..Default::default()
            }],
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    let fresh_check = collect_all_text(&rt, view::MAP_EXPLICIT_CHECK_KEY);
    assert!(fresh_check.contains("Reachable"), "{fresh_check}");

    // 2. Server invalidates check age on wake / network roam (`Some -> None`):
    //    cached "Reachable" observation MUST be withdrawn immediately.
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 4,
            connections: Vec::new(),
            remotes: vec![RemoteConnectivitySnapshot {
                remote: "Studio".to_owned(),
                way_checks: Vec::new(),
                last_check_age_ms: None,
                ..Default::default()
            }],
            incoming_history: Vec::new(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    let post_roam_check = collect_all_text(&rt, view::MAP_EXPLICIT_CHECK_KEY);
    assert!(
        post_roam_check.contains("Not checked") && !post_roam_check.contains("Reachable"),
        "cached check must be withdrawn when server clears last_check_age_ms on roam/wake: {post_roam_check}"
    );

    // 3. Stream loss marks evidence stale: inspector and copied diagnostics must report
    //    Unavailable / Unknown rather than "none" or "No attempts in progress.".
    rt.update(|w, _| {
        w.land_local_connectivity_stream_lost();
    });
    rt.frame(1.0 / 60.0);
    let stale_inspector = collect_all_text(&rt, view::MAP_INSPECTOR_KEY);
    assert!(
        stale_inspector.contains("Live path evidence unavailable (stale)."),
        "{stale_inspector}"
    );
    assert!(
        stale_inspector.contains("Attempts unknown (evidence stale)."),
        "{stale_inspector}"
    );
    assert!(
        stale_inspector.contains("Recovery status unknown (evidence stale)."),
        "{stale_inspector}"
    );
    assert!(
        !stale_inspector.contains("No attempts in progress."),
        "{stale_inspector}"
    );

    press(&mut rt, view::MAP_COPY_DIAGNOSTICS_KEY);
    let stale_copy = copied_log
        .borrow()
        .last()
        .cloned()
        .expect("stale diagnostics copy written");
    assert!(
        stale_copy.contains("Live paths: Unavailable (evidence stale)"),
        "{stale_copy}"
    );
    assert!(
        stale_copy.contains("Attempts: Unknown (evidence stale)"),
        "{stale_copy}"
    );
    assert!(
        stale_copy.contains("Recovery: Unknown (evidence stale)"),
        "{stale_copy}"
    );
    assert!(!stale_copy.contains("Live paths: none"), "{stale_copy}");
    assert!(!stale_copy.contains("Attempts: none"), "{stale_copy}");
    assert!(!stale_copy.contains("Recovery: none"), "{stale_copy}");
}

#[test]
fn copied_diagnostics_aligns_connection_slot_distinguishes_quic_loss_and_classifies_custom_read_only_grant()
 {
    use shaman_protocol::{
        ConnectivityTransitionKind, PathLatencyReading, PathLossReading, PeerCapability,
        RedactedHistoryEntry,
    };

    let opened = Opening::new().open();
    let mut rt = opened.rt;
    let copied_log = opened.recorded.copied;
    let _asks = running(&mut rt);

    // Custom read-only grant (SessionsRead + NetworkRead): not a preset named "Observe".
    let custom_ro = PeerGrant::new(
        [PeerCapability::SessionsRead, PeerCapability::NetworkRead],
        PostureCeiling::Routine,
    );
    let remote = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(custom_ro),
    );
    land(
        &mut rt,
        server(ManagedEvent::OwnFingerprint(OWN_FP.to_owned())),
    );
    land(&mut rt, server(ManagedEvent::Remotes(vec![remote])));
    land(&mut rt, server(ManagedEvent::Peers(Vec::new())));

    let mut quic_path = PathInstance::new("p-quic-2", ServingPathKind::DirectQuic);
    quic_path.latency = PathLatencyReading::Measured {
        smoothed_ms: 19,
        sample_age_ms: 1_000,
    };
    quic_path.loss = PathLossReading::Unavailable;

    let mut h2_path = PathInstance::new("p-h2-1", ServingPathKind::DirectTcp);
    h2_path.latency = PathLatencyReading::Unavailable;
    h2_path.loss = PathLossReading::Unavailable;

    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 1,
            connections: vec![
                LiveConnectionRecord {
                    connection_id: "conn-out-1".to_owned(),
                    correlation_id: None,
                    direction: ConnectionDirection::Outgoing,
                    peer_fingerprint: STUDIO_FP.to_owned(),
                    remote_alias: Some("Studio".to_owned()),
                    peer_id: None,
                    primary: Some(h2_path),
                    backups: Vec::new(),
                    backup_evidence: BackupEvidence::Complete,
                    work_state: ConnectionWorkState::CarryingWork,
                    subscriptions: Vec::new(),
                    missing_evidence: Vec::new(),
                },
                LiveConnectionRecord {
                    connection_id: "conn-out-2".to_owned(),
                    correlation_id: None,
                    direction: ConnectionDirection::Outgoing,
                    peer_fingerprint: STUDIO_FP.to_owned(),
                    remote_alias: Some("Studio".to_owned()),
                    peer_id: None,
                    primary: Some(quic_path),
                    backups: Vec::new(),
                    backup_evidence: BackupEvidence::Complete,
                    work_state: ConnectionWorkState::CarryingWork,
                    subscriptions: Vec::new(),
                    missing_evidence: Vec::new(),
                },
            ],
            remotes: vec![RemoteConnectivitySnapshot {
                remote: "Studio".to_owned(),
                history: vec![RedactedHistoryEntry {
                    sequence: 2,
                    remote_slot: 1,
                    connection_id: Some("conn-out-2".to_owned()),
                    connection_slot: Some(2),
                    direction: Some(ConnectionDirection::Outgoing),
                    transition: ConnectivityTransitionKind::Connected,
                    path: Some(ServingPathKind::DirectQuic),
                    repeat_count: 1,
                    elapsed_ms: 5_000,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            incoming_history: Vec::new(),
            ..Default::default()
        });
        w.pose_network_map(
            MapSelection::Connection {
                fingerprint: STUDIO_FP.to_owned(),
                direction: ConnectionDirection::Outgoing,
                pairing_key: "Studio".to_owned(),
                connection_id: "conn-out-2".to_owned(),
            },
            MapPresentation::Graph,
        );
    });
    rt.frame(1.0 / 60.0);

    // 1. Inspecting 2nd QUIC connection: slot aligns as conn-2, custom grant is Read-only,
    //    and QUIC PathLossReading::Unavailable says "currently unavailable on this QUIC path"
    //    (NOT "unsupported on this transport").
    press(&mut rt, view::MAP_COPY_DIAGNOSTICS_KEY);
    let quic_copy = copied_log.borrow().last().cloned().unwrap();
    assert!(
        quic_copy.contains("Access: Read-only"),
        "custom read-only grant must classify as Read-only: {quic_copy}"
    );
    assert!(
        quic_copy.contains("Connection conn-2 (live): Direct · QUIC"),
        "2nd connection ref must match history slot conn-2: {quic_copy}"
    );
    assert!(
        quic_copy.contains("remote-1 · conn-2 · Connected"),
        "{quic_copy}"
    );
    assert!(
        quic_copy.contains("Estimated packet loss is currently unavailable on this QUIC path."),
        "QUIC unavailable loss must not be called unsupported: {quic_copy}"
    );
    assert!(
        !quic_copy.contains("unsupported on this transport"),
        "QUIC path must not claim loss is unsupported: {quic_copy}"
    );

    // 2. Inspecting 1st HTTP/2 connection: transport genuinely does not support loss/RTT.
    rt.update(|w, _| {
        let snap = w.network_map.snapshot().clone();
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .select(
                MapSelection::Connection {
                    fingerprint: STUDIO_FP.to_owned(),
                    direction: ConnectionDirection::Outgoing,
                    pairing_key: "Studio".to_owned(),
                    connection_id: "conn-out-1".to_owned(),
                },
                &snap,
            );
    });
    rt.frame(1.0 / 60.0);
    press(&mut rt, view::MAP_COPY_DIAGNOSTICS_KEY);
    let h2_copy = copied_log.borrow().last().cloned().unwrap();
    assert!(
        h2_copy.contains("Connection unnumbered-1 (live)"),
        "connection with no history slot must use unnumbered fallback to avoid slot collision: {h2_copy}"
    );
    assert!(
        h2_copy.contains("Estimated packet loss is unsupported on this transport."),
        "HTTP/2 path should explain unsupported loss: {h2_copy}"
    );
}

#[test]
fn network_map_logs_history_and_diagnostics_copy_redact_identifiers_credentials_and_raw_errors() {
    use std::sync::{Arc, Mutex};
    use tracing::field::{Field, Visit};
    use tracing::{Event, Id, Metadata, Subscriber, span};

    #[derive(Clone, Default)]
    struct CapturingSubscriber {
        lines: Arc<Mutex<Vec<String>>>,
    }

    struct StringVisitor(String);
    impl Visit for StringVisitor {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            use std::fmt::Write;
            let _ = write!(&mut self.0, "{}={:?} ", field.name(), value);
        }
    }

    impl Subscriber for CapturingSubscriber {
        fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _span: &span::Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _span: &Id, _values: &span::Record<'_>) {}
        fn record_follows_from(&self, _span: &Id, _follows: &Id) {}
        fn event(&self, event: &Event<'_>) {
            let mut visitor = StringVisitor(String::new());
            event.record(&mut visitor);
            self.lines.lock().unwrap().push(visitor.0);
        }
        fn enter(&self, _span: &Id) {}
        fn exit(&self, _span: &Id) {}
    }

    let subscriber = CapturingSubscriber::default();
    let captured = subscriber.lines.clone();

    let copied = tracing::subscriber::with_default(subscriber, || {
        let opened = Opening::new().open();
        let mut rt = opened.rt;
        let copied_log = opened.recorded.copied;
        crate::testing::pose(&mut rt, "network-map-evidence-revealed");

        // Trigger an explicit connectivity check failure carrying sensitive tokens/IPs/raw errors.
        rt.update(|w, _| {
            w.check_remote_connectivity("Studio");
            w.land_remote_connectivity_checked(
                "Studio".to_owned(),
                Err(crate::run::own::ProviderFailure {
                    kind: None,
                    message:
                        "TLS dial error to studio.secret.lan (192.168.1.40:7443) bearer=sk-log-secret"
                            .to_owned(),
                }),
            );
        });
        rt.frame(1.0 / 60.0);

        press(&mut rt, view::MAP_COPY_DIAGNOSTICS_KEY);
        copied_log.borrow().last().cloned().unwrap()
    });

    let logs = captured.lock().unwrap().join("\n");
    for (surface, content) in [
        ("logs", logs.as_str()),
        ("copied diagnostics", copied.as_str()),
    ] {
        for forbidden in [
            "Studio",
            "aaaa1111",
            "192.168.1.40",
            "studio.secret.lan",
            "relay.shaman.example",
            "en0",
            "sk-log-secret",
            "TLS dial error",
        ] {
            assert!(
                !content.contains(forbidden),
                "{surface} leaked forbidden token {forbidden:?}:\n{content}"
            );
        }
    }
}

#[test]
fn tailscale_address_match_direct_relay_opt_out_stale_denied_and_scenes() {
    use crate::network_map::model;
    use crate::testing::{land, pose, server};
    use shaman_managed_client::ManagedEvent;
    use shaman_protocol::{
        BackupEvidence, ConnectionDirection, ConnectionWorkState, EffectiveSettings,
        LiveConnectionRecord, LocalConnectivitySnapshot, MissingConnectionEvidence, PathInstance,
        ServingPathKind, SettingsSnapshot, TailscaleAddressMatch, TailscaleStatusStanding,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    // 1. Named scenes pose and draw cleanly with separate Shaman transport and Tailscale rows.
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "network-map-tailscale-match");
    let ts_row_text = collect_all_text(&rt, view::MAP_CONNECTION_TAILSCALE_KEY);
    assert!(
        ts_row_text.contains("Address match"),
        "inspector must label Address match separately: {ts_row_text}"
    );
    let ts_detail_text = collect_all_text(&rt, view::MAP_CONNECTION_TAILSCALE_DETAIL_KEY);
    assert!(
        ts_detail_text.contains("Address matches a Tailscale peer")
            && ts_detail_text.contains("Exact carriage remains unknown"),
        "inspector detail must explain address match without claiming carriage: {ts_detail_text}"
    );

    // Relay connection in the same scene must apply Tailscale badge ONLY to the local leg.
    let relay_conn = rt
        .state
        .network_map
        .snapshot()
        .connection(
            STUDIO_FP,
            ConnectionDirection::Outgoing,
            "Studio",
            "conn-out-ts-relay",
        )
        .expect("relay connection present")
        .clone();
    assert!(
        relay_conn
            .primary
            .as_ref()
            .and_then(|p| p.tailscale_match.as_ref())
            .is_some_and(|m| m.relay_local_leg_only),
        "relay connection must scope Tailscale match to local leg only"
    );
    let relay_label = model::connection_edge_label(&relay_conn, false);
    assert!(
        relay_label.contains("Relay · QUIC")
            && relay_label.contains("Local leg · Tailscale: Address match"),
        "relay edge label must keep Shaman transport separate and scope Tailscale to local leg: {relay_label}"
    );

    // Switch to searchable list: both connections render with separate Shaman transport + Tailscale tag.
    rt.update(|w, tx| {
        crate::network_map::mutate_target(w, &MapTarget::InPlace, tx, |m, _, _| {
            m.presentation = MapPresentation::List;
        });
    });
    rt.frame(1.0 / 60.0);
    let direct_list_el = element(&rt, &view::list_connection_key("conn-out-ts-direct"));
    let direct_list_label = direct_list_el.label.as_deref().unwrap_or("");
    assert!(
        direct_list_label.contains("Direct · QUIC")
            && direct_list_label.contains("Tailscale: Address match"),
        "list row must keep Shaman transport and Tailscale address match separate: {direct_list_label}"
    );

    // 2. Opt-out mid-view via SettingsSnapshot immediately clears derived Address match labels
    //    across graph, list, and inspector without waiting for a new connectivity snapshot.
    let mut opted_out = EffectiveSettings::default();
    opted_out.network_map.tailscale = false;
    let settings_snap = SettingsSnapshot {
        settings: opted_out,
        ..Default::default()
    };
    land(
        &mut rt,
        server(ManagedEvent::SettingsSnapshot(settings_snap)),
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.network_map.snapshot().tailscale_status,
        TailscaleStatusStanding::Disabled
    );
    assert!(
        rt.find(view::MAP_CONNECTION_TAILSCALE_KEY).is_none(),
        "opting out mid-view must hide Tailscale inspector row immediately"
    );
    let direct_list_after_opt_out = element(&rt, &view::list_connection_key("conn-out-ts-direct"));
    let opt_out_label = direct_list_after_opt_out.label.as_deref().unwrap_or("");
    assert!(
        !opt_out_label.contains("Address match") && opt_out_label.contains("Direct · QUIC"),
        "opting out mid-view must clear derived Address match while preserving Shaman transport: {opt_out_label}"
    );

    // 3. Denied scene explains permission denial while keeping Shaman transport healthy.
    let mut rt_denied = Opening::new().open().rt;
    pose(&mut rt_denied, "network-map-tailscale-denied");
    let denied_row_text = collect_all_text(&rt_denied, view::MAP_CONNECTION_TAILSCALE_KEY);
    assert!(
        denied_row_text.contains("Permission denied"),
        "denied scene must explain permission denial: {denied_row_text}"
    );
    let denied_detail_text =
        collect_all_text(&rt_denied, view::MAP_CONNECTION_TAILSCALE_DETAIL_KEY);
    assert!(
        denied_detail_text.contains("existing permissions"),
        "denied detail must explain existing permissions: {denied_detail_text}"
    );

    // 4. Configured server TTL expiry: a custom `tailscale_sample_ttl_ms` (5 s) is honored
    //    rather than hardcoding 30 s — advancing the UI clock past 5 s clears Address match
    //    and transitions standing to Stale.
    let mut rt_stale = Opening::new().open().rt;
    pose(&mut rt_stale, "network-map-tailscale-match");
    rt_stale.update(|w, _| {
        let mut primary = PathInstance::new("path-out-stale", ServingPathKind::DirectQuic);
        primary.tailscale_match = Some(TailscaleAddressMatch {
            sample_age_ms: 4_500,
            relay_local_leg_only: false,
            ..Default::default()
        });
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 40,
            connections: vec![LiveConnectionRecord {
                connection_id: "conn-out-ts-direct".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(primary),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: Vec::new(),
                missing_evidence: Vec::new(),
            }],
            tailscale_status: TailscaleStatusStanding::Available,
            tailscale_sample_age_ms: Some(4_500),
            tailscale_sample_ttl_ms: Some(5_000),
            ..Default::default()
        });
    });
    rt_stale.frame(1.0 / 60.0);
    assert!(
        collect_all_text(&rt_stale, view::MAP_CONNECTION_TAILSCALE_KEY).contains("Address match")
    );
    // Advance clock by 2 seconds (total age 6.5 s > configured 5 s TTL).
    rt_stale.frame(2.0);
    assert_eq!(
        rt_stale.state.network_map.snapshot().tailscale_status,
        TailscaleStatusStanding::Stale
    );
    assert!(
        collect_all_text(&rt_stale, view::MAP_CONNECTION_TAILSCALE_KEY).contains("Stale"),
        "expired Tailscale sample must clear Address match and show Stale"
    );

    // 5. Redacted diagnostic history copy on a remote with Tailscale match never leaks
    //    Tailscale peer names, IPs, or tailnet names.
    let mut history = shaman_protocol::ConnectivityHistory::default();
    history.record(
        "Studio",
        shaman_protocol::ConnectivityTransitionKind::Connected,
        Some(ServingPathKind::DirectQuic),
        shaman_protocol::RemoteDiagnosticReason::None,
        1_000,
    );
    let redacted_copy = history.redacted_copy(Some("Studio"), 2_000);
    assert!(
        !redacted_copy.contains("100.80.")
            && !redacted_copy.contains("fd7a:115c")
            && !redacted_copy.contains("ts.net")
            && !redacted_copy.contains("Studio"),
        "redacted diagnostic copy must never leak Tailscale identifiers or names: {redacted_copy}"
    );

    // 5. Absent (`Unavailable`) hides enrichment quietly.
    rt_stale.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 41,
            connections: vec![LiveConnectionRecord {
                connection_id: "conn-out-ts-direct".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance::new(
                    "path-out-absent",
                    ServingPathKind::DirectQuic,
                )),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: Vec::new(),
                missing_evidence: vec![MissingConnectionEvidence::Backups],
            }],
            tailscale_status: TailscaleStatusStanding::Unavailable,
            tailscale_sample_age_ms: None,
            ..Default::default()
        });
    });
    rt_stale.frame(1.0 / 60.0);
    assert!(
        rt_stale.find(view::MAP_CONNECTION_TAILSCALE_KEY).is_none(),
        "absent Tailscale installation must hide enrichment quietly"
    );
}

#[test]
fn tailscale_likely_routes_peer_status_derp_transition_and_discovery_surviving_status_failure() {
    use crate::testing::pose;
    use shaman_protocol::{
        BackupEvidence, ConnectionDirection, ConnectionWorkState, LiveConnectionRecord,
        LocalConnectivitySnapshot, LocalDiscoveryAssociation, LocalDiscoveryInterfaceGroup,
        LocalDiscoveryInterfaceKind, LocalDiscoveryPlatformSupport, LocalDiscoverySnapshot,
        LocalDiscoveryStanding, PathInstance, ServingPathKind, TailscaleAddressMatch,
        TailscaleAttribution, TailscalePeerCarrier, TailscaleRouteKind, TailscaleStatusStanding,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    // 1. Likely via Tailscale + DERP scene: Shaman stays Direct · QUIC with NO Shaman relay node,
    //    NO false backup, and clear peer status + UDP/DERP coexistence note in inspector.
    let mut rt_likely = Opening::new().open().rt;
    pose(&mut rt_likely, "network-map-tailscale-likely");
    {
        let map = rt_likely
            .state
            .network_map
            .window(&MapTarget::InPlace)
            .expect("in-place map");
        assert!(
            map.graph
                .world_position(&rune_kit::GraphNodeId::from(
                    crate::network_map::model::RELAY_NODE_ID
                ))
                .is_none(),
            "graph must not render a Shaman relay node when Shaman is direct"
        );
    }
    let ts_badge = collect_all_text(&rt_likely, view::MAP_CONNECTION_TAILSCALE_KEY);
    assert!(
        ts_badge.contains("Likely via Tailscale"),
        "corroborated socket and tunnel must show Likely via Tailscale: {ts_badge}"
    );
    let ts_route = collect_all_text(&rt_likely, view::MAP_CONNECTION_TAILSCALE_ROUTE_KEY);
    assert!(
        ts_route.contains("Corroborated local socket and tunnel"),
        "inspector must show corroborated local socket and tunnel: {ts_route}"
    );
    let ts_peer = collect_all_text(&rt_likely, view::MAP_CONNECTION_TAILSCALE_PEER_STATUS_KEY);
    assert!(
        ts_peer.contains("DERP"),
        "inspector must show fresh active peer carrier DERP: {ts_peer}"
    );
    let ts_peer_detail =
        collect_all_text(&rt_likely, view::MAP_CONNECTION_TAILSCALE_PEER_DETAIL_KEY);
    assert!(
        ts_peer_detail.contains("Tailscale peer reports DERP · 3s ago")
            && ts_peer_detail.contains("UDP and DERP may coexist")
            && ts_peer_detail.contains("exact carriage for this Shaman flow remains unknown"),
        "inspector peer detail must explain age, coexistence, and unknown flow carriage: {ts_peer_detail}"
    );

    // 2. Corroborated subnet router scene (plain Direct UDP — home Relay field does not infer DERP).
    let mut rt_subnet = Opening::new().open().rt;
    pose(&mut rt_subnet, "network-map-tailscale-subnet-router");
    assert!(
        collect_all_text(&rt_subnet, view::MAP_CONNECTION_TAILSCALE_ROUTE_KEY)
            .contains("Corroborated subnet router")
    );
    let subnet_peer = collect_all_text(&rt_subnet, view::MAP_CONNECTION_TAILSCALE_PEER_STATUS_KEY);
    assert!(
        subnet_peer.contains("Direct (UDP)") && !subnet_peer.contains("DERP"),
        "direct UDP peer must not infer DERP from home Relay field: {subnet_peer}"
    );
    assert!(
        collect_all_text(&rt_subnet, view::MAP_CONNECTION_TAILSCALE_PEER_DETAIL_KEY)
            .contains("4s ago")
    );

    // 3. Selected exit node scene (peer relay status + onward carriage unknown).
    let mut rt_exit = Opening::new().open().rt;
    pose(&mut rt_exit, "network-map-tailscale-exit-node");
    assert!(
        collect_all_text(&rt_exit, view::MAP_CONNECTION_TAILSCALE_ROUTE_KEY)
            .contains("Selected exit node")
    );
    assert!(
        collect_all_text(&rt_exit, view::MAP_CONNECTION_TAILSCALE_PEER_STATUS_KEY)
            .contains("Peer relay")
    );
    assert!(
        collect_all_text(&rt_exit, view::MAP_CONNECTION_TAILSCALE_DETAIL_KEY)
            .contains("Onward carriage beyond the exit node")
    );

    // 4. Live DERP transition while Shaman stays direct: verify NO false Shaman relay,
    //    backup, or handoff in graph, list, accessibility labels, or history, AND
    //    preserve node positions and selection. Also verify independent local discovery
    //    stays valid when Tailscale status subsequently fails!
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "network-map-tailscale-likely");
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(
            Some(1),
            Some(1),
            PassiveStandingUpdate::Loaded(standing_with_discovery(LocalDiscoverySnapshot {
                standing: LocalDiscoveryStanding::Active,
                browse_generation: 1,
                correlation_support: LocalDiscoveryPlatformSupport::PendingHardwareVerification,
                inferred_groups: Vec::new(),
                groups: vec![LocalDiscoveryInterfaceGroup {
                    interface_index: 4,
                    interface_name: "en0".to_owned(),
                    interface_kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
                    interface_description: Some("Wi-Fi".to_owned()),
                    wifi_name: Some("StudioNet".to_owned()),
                    browse_generation: 1,
                    continuity_generation: 1,
                    freshest_age_ms: 800,
                    associations: vec![LocalDiscoveryAssociation {
                        fingerprint: STUDIO_FP.to_owned(),
                        remote_name: "Studio".to_owned(),
                        age_ms: 800,
                        expires_in_ms: 29_200,
                    }],
                }],
            })),
            Vec::new(),
        );
        let mut initial_primary =
            PathInstance::new("path-direct-steady", ServingPathKind::DirectQuic);
        initial_primary.last_response_age_ms = Some(500);
        initial_primary.tailscale_match = Some(TailscaleAddressMatch {
            sample_age_ms: 2_000,
            relay_local_leg_only: false,
            attribution: TailscaleAttribution::LikelyViaTailscale,
            route_kind: TailscaleRouteKind::DirectPeer,
            peer_carrier: TailscalePeerCarrier::Direct,
        });
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 50,
            connections: vec![LiveConnectionRecord {
                connection_id: "conn-out-ts-likely".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(initial_primary),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: Vec::new(),
                missing_evidence: Vec::new(),
            }],
            tailscale_status: TailscaleStatusStanding::Available,
            tailscale_sample_age_ms: Some(2_000),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);

    let studio_pos_before = rt
        .state
        .network_map
        .window(&MapTarget::InPlace)
        .unwrap()
        .graph
        .world_position(&rune_kit::GraphNodeId::from(STUDIO_FP))
        .expect("studio node present");
    let selection_before = rt
        .state
        .network_map
        .window(&MapTarget::InPlace)
        .unwrap()
        .selection
        .clone();

    // Transition Tailscale peer from Direct (UDP) -> DERP while Shaman stays Direct · QUIC.
    rt.update(|w, _| {
        let mut derp_primary = PathInstance::new("path-direct-steady", ServingPathKind::DirectQuic);
        derp_primary.last_response_age_ms = Some(600);
        derp_primary.tailscale_match = Some(TailscaleAddressMatch {
            sample_age_ms: 3_000,
            relay_local_leg_only: false,
            attribution: TailscaleAttribution::LikelyViaTailscale,
            route_kind: TailscaleRouteKind::DirectPeer,
            peer_carrier: TailscalePeerCarrier::Derp,
        });
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 51,
            connections: vec![LiveConnectionRecord {
                connection_id: "conn-out-ts-likely".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(derp_primary),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: Vec::new(),
                missing_evidence: Vec::new(),
            }],
            tailscale_status: TailscaleStatusStanding::Available,
            tailscale_sample_age_ms: Some(3_000),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);

    // Graph invariants: no Shaman relay node, node position & selection preserved,
    // edge label and accessibility label stay Direct · QUIC · Likely via Tailscale · No backup.
    let after_derp_snap = rt.state.network_map.snapshot().clone();
    let win = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
    assert!(
        win.graph
            .world_position(&rune_kit::GraphNodeId::from(
                crate::network_map::model::RELAY_NODE_ID
            ))
            .is_none(),
        "Tailscale DERP transition must not add a Shaman relay node"
    );
    assert_eq!(
        win.graph
            .world_position(&rune_kit::GraphNodeId::from(STUDIO_FP))
            .unwrap(),
        studio_pos_before,
        "Tailscale DERP transition must preserve node positions"
    );
    assert_eq!(
        win.selection, selection_before,
        "Tailscale DERP transition must preserve selection"
    );
    let studio_node = after_derp_snap.machine(STUDIO_FP).unwrap();
    let edge_label = crate::network_map::model::connection_edge_label(
        &studio_node.outgoing[0].connections[0],
        false,
    );
    assert!(
        edge_label.contains("Direct · QUIC")
            && edge_label.contains("Likely via Tailscale")
            && edge_label.contains("No backup")
            && !edge_label.contains("Relay")
            && !edge_label.contains("DERP")
            && !edge_label.contains("Backup ready")
            && !edge_label.contains("Handoff"),
        "graph edge label must stay Direct · QUIC with no false relay/backup/handoff: {edge_label}"
    );
    // Assert directly on the drawn graph edge's accessibility label in the Rune tree:
    // verify the live drawn graph edge carries Direct · QUIC · Likely via Tailscale · No backup
    // and never introduces a false Shaman relay, DERP, backup, or handoff label.
    let drawn_edge_labels: Vec<String> = crate::testing::within(&rt, view::MAP_GRAPH_KEY)
        .into_iter()
        .filter_map(|el| el.label.or(el.text))
        .filter(|text| text.contains("Likely via Tailscale"))
        .collect();
    assert!(
        !drawn_edge_labels.is_empty(),
        "drawn graph must expose the Direct · QUIC · Likely via Tailscale edge label"
    );
    for drawn_label in &drawn_edge_labels {
        assert!(
            drawn_label.contains("Direct · QUIC")
                && drawn_label.contains("No backup")
                && !drawn_label.contains("Relay")
                && !drawn_label.contains("DERP")
                && !drawn_label.contains("Backup ready")
                && !drawn_label.contains("Handoff"),
            "drawn graph edge accessibility label must not report false Shaman relay/backup/handoff: {drawn_label}"
        );
    }

    // Accessibility label on list view: switch to List and verify no false relay/backup/handoff.
    rt.update(|w, _| {
        if let Some(map) = w.network_map.window_mut(&MapTarget::InPlace) {
            map.presentation = MapPresentation::List;
        }
    });
    rt.frame(1.0 / 60.0);
    let conn_row_key = view::list_connection_key("conn-out-ts-likely");
    let conn_row_text = collect_all_text(&rt, &conn_row_key);
    assert!(
        conn_row_text.contains("Direct · QUIC")
            && conn_row_text.contains("Likely via Tailscale")
            && conn_row_text.contains("No backup")
            && !conn_row_text.contains("Relay")
            && !conn_row_text.contains("DERP")
            && !conn_row_text.contains("Backup ready")
            && !conn_row_text.contains("Handoff"),
        "list connection row must stay Direct · QUIC with no false relay/backup/handoff: {conn_row_text}"
    );
    let conn_row = element(&rt, &conn_row_key);
    let a11y = conn_row.label.as_deref().unwrap_or("");
    assert!(
        !a11y.contains("Relay") && !a11y.contains("Backup ready") && !a11y.contains("Handoff"),
        "accessibility label must not report false Shaman relay/backup/handoff: {a11y}"
    );

    // History invariant: zero false Shaman transitions recorded on the pairing.
    assert!(
        studio_node.outgoing[0].history.is_empty(),
        "Tailscale DERP transition must record zero false Shaman history transitions"
    );

    // 5. Tailscale status failure (`Stale`) clears derived Tailscale labels while
    //    keeping the independent local discovery group and live Shaman connection valid.
    rt.update(|w, _| {
        let mut steady_primary =
            PathInstance::new("path-direct-steady", ServingPathKind::DirectQuic);
        steady_primary.last_response_age_ms = Some(700);
        steady_primary.tailscale_match = None;
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 52,
            connections: vec![LiveConnectionRecord {
                connection_id: "conn-out-ts-likely".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(steady_primary),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: Vec::new(),
                missing_evidence: Vec::new(),
            }],
            tailscale_status: TailscaleStatusStanding::Stale,
            tailscale_sample_age_ms: None,
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    let after_fail_snap = rt.state.network_map.snapshot();
    assert_eq!(
        after_fail_snap.tailscale_status,
        TailscaleStatusStanding::Stale
    );
    assert_eq!(
        after_fail_snap.discovery_groups.len(),
        1,
        "independent local discovery group must remain valid through Tailscale status failure"
    );
    assert_eq!(
        after_fail_snap.discovery_groups[0].display_label,
        "StudioNet"
    );
    assert!(
        after_fail_snap.machine(STUDIO_FP).unwrap().has_active(),
        "live Shaman connection must remain active through Tailscale status failure"
    );
}

#[test]
fn remote_latency_history_scene_renders_latency_gap_history_redacted_copy_and_purges_on_withdrawal()
{
    use crate::testing::pose;
    use shaman_protocol::{RemoteNetworkTopologySnapshot, ReporterCoverage, ReporterCoverageState};

    const STUDIO_FP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "network-map-remote-latency-history");

    let inspector = collect_all_text(&rt, MAP_INSPECTOR_KEY);
    assert!(
        inspector.contains("24 ms · last measured 42s ago"),
        "primary historical latency reading must appear: {inspector}"
    );
    assert!(
        inspector.contains("11 ms · 3s ago"),
        "backup independent latency reading must appear: {inspector}"
    );
    assert!(
        inspector.contains("Traffic rates, packet loss, and session activity stay local"),
        "local-only privacy boundary note must appear: {inspector}"
    );
    assert!(
        inspector.contains("Coverage gap"),
        "unrecoverable coverage gap notice must appear: {inspector}"
    );
    assert!(
        inspector.contains("3m ago · Path changed · Direct · QUIC → Relay · QUIC"),
        "permitted remote handoff event with original age must appear: {inspector}"
    );
    assert!(
        inspector.contains("Reason: stale path"),
        "selected remote history event detail must appear: {inspector}"
    );

    // Copy diagnostics uses strict redacted allowlist: includes latency, ages,
    // transport kinds, anonymous conn-1, relative timing, and reason — never
    // machine names, fingerprints, addresses, packet loss, or traffic rates.
    let copied = {
        let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
        rt.state
            .network_map
            .snapshot()
            .redacted_diagnostics_for(
                &map.selection,
                map.ended_connection.as_deref(),
                map.revealed_remote_detail(),
            )
            .expect("redacted diagnostics available for reported connection")
    };
    assert!(copied.contains("Shaman network diagnostics (redacted)"));
    assert!(copied.contains("conn-1"));
    assert!(copied.contains("24 ms · last measured 42s ago"));
    assert!(copied.contains("11 ms · 3s ago"));
    assert!(copied.contains("3m ago · conn-1 · Path changed"));
    assert!(copied.contains("stale path"));
    assert!(
        !copied.contains("Studio")
            && !copied.contains("iPhone")
            && !copied.contains(STUDIO_FP)
            && !copied.contains("KiB/s")
            && !copied.contains("B/s"),
        "redacted remote diagnostics must never leak names, fingerprints, or rates: {copied}"
    );

    // Lost authority / withdrawal purges history, selection, and derived values immediately.
    rt.update(|w, _| {
        w.land_remote_topology_snapshot(RemoteNetworkTopologySnapshot {
            server_epoch: 1,
            revision: 4,
            coverage: vec![ReporterCoverage {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: "Studio".to_owned(),
                state: ReporterCoverageState::AccessRestricted,
                disclosed_relationship_count: 0,
                stale: false,
                delayed: false,
                last_progress_age_ms: None,
                expires_in_ms: None,
            }],
            reports: Vec::new(),
        });
    });
    rt.frame(1.0 / 60.0);

    let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
    assert_eq!(
        map.selection,
        MapSelection::ThisMachine,
        "withdrawn remote connection selection must be purged immediately"
    );
    assert_eq!(
        map.selected_remote_history_event_id, None,
        "selected remote history event must be purged immediately"
    );
    assert!(
        rt.state
            .network_map
            .snapshot()
            .reported_relationships
            .is_empty(),
        "withdrawn remote relationships and history must be cleared"
    );
}

#[test]
fn reconciled_scene_counts_matched_connection_once_shows_reports_differ_with_ages_and_full_coverage()
 {
    use shaman_protocol::{
        DisclosedBackupEvidence, DisclosedConnection, DisclosedConnectionState,
        DisclosedConnectivity, DisclosedDirection, DisclosedPath, DisclosedPathKind,
        DisclosedRelationship, DisclosedRelayLegCarrier, RemoteNetworkTopologySnapshot,
        RemoteTopologyReport, ReporterCoverage, ReporterCoverageState,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";
    const MINI_FP: &str = "bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000aaaa1111";
    const CORR_ID: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90";

    let mut rt = Opening::new().os(Form::Dark).open().rt;
    crate::testing::pose(&mut rt, "network-map-reconciled");

    // 1. Coverage banner explains all gap kinds without ever mentioning "version" or "floor".
    let coverage_text = collect_all_text(&rt, super::view::MAP_COVERAGE_BANNER_KEY);
    assert!(
        coverage_text.contains("2 of 7 servers reporting"),
        "expected distinct outgoing server coverage summary: {coverage_text}"
    );
    assert!(coverage_text.contains("Studio · Reporting · updates delayed"));
    assert!(coverage_text.contains("Mini · Reporting"));
    assert!(coverage_text.contains("Lab · Access restricted · network read not allowed"));
    assert!(coverage_text.contains("Legacy · Shaman on Legacy needs updating"));
    assert!(coverage_text.contains("Newer · Shaman on this machine needs updating"));
    assert!(coverage_text.contains("IdleBox · Not connected · no existing connection"));
    assert!(coverage_text.contains("StaleBox · Stale · waiting for fresh report"));
    let lower_cov = coverage_text.to_ascii_lowercase();
    assert!(
        !lower_cov.contains("version"),
        "coverage leaked version: {coverage_text}"
    );
    assert!(
        !lower_cov.contains("floor"),
        "coverage leaked floor: {coverage_text}"
    );

    // 2. Positively matched Studio -> Mini connection is counted ONCE (1 edge, not 2).
    {
        let w = &rt.state;
        let snap = w.network_map.snapshot();
        let reconciled = snap
            .reconciled_pairing(STUDIO_FP, MINI_FP)
            .expect("Studio -> Mini reconciled pairing exists");
        assert_eq!(reconciled.exact_connection_count, Some(1));
        assert!(reconciled.has_disagreement);

        let map = w
            .network_map
            .window(&MapTarget::InPlace)
            .expect("in-place map");
        let studio_to_mini_edges: Vec<_> = map
            .graph
            .edges()
            .iter()
            .filter(|e| e.from.node.as_str() == STUDIO_FP && e.to.node.as_str() == MINI_FP)
            .collect();
        assert_eq!(
            studio_to_mini_edges.len(),
            1,
            "positively matched connection must be drawn once, not duplicated: {studio_to_mini_edges:?}"
        );
        assert!(
            studio_to_mini_edges[0]
                .label
                .as_deref()
                .is_some_and(|l| l.contains("Reports differ · Studio (2s ago) vs Mini (6s ago)")),
            "matched disagreeing edge must include Reports differ with both sources and ages: {:?}",
            studio_to_mini_edges[0].label
        );
    }

    // 3. Inspector shows Reports differ with both sources and compact ages, without splicing primary/backup.
    let inspector_text = collect_all_text(&rt, MAP_INSPECTOR_KEY);
    assert!(
        inspector_text.contains("Reports differ"),
        "inspector must show Reports differ: {inspector_text}"
    );
    assert!(
        inspector_text.contains("Studio · 2s ago"),
        "inspector must attribute Studio with age: {inspector_text}"
    );
    assert!(
        inspector_text.contains("Direct · QUIC · Backup ready · Relay · QUIC"),
        "Studio's primary and backup must stay intact: {inspector_text}"
    );
    assert!(
        inspector_text.contains("Mini · 6s ago"),
        "inspector must attribute Mini with age: {inspector_text}"
    );
    assert!(
        inspector_text.contains("Relay · QUIC · WebSocket on reporter · No backup"),
        "Mini's primary and backup must stay intact (never spliced): {inspector_text}"
    );

    // 3b. List mode presents the matched connection ONCE with Reports differ, both sources, and ages.
    rt.update(|w, _| {
        if let Some(map) = w.network_map.window_mut(&MapTarget::InPlace) {
            map.presentation = MapPresentation::List;
        }
    });
    rt.frame(1.0 / 60.0);
    let list_reported = collect_all_text(&rt, super::view::MAP_LIST_REPORTED_KEY);
    assert!(
        list_reported.contains("Reports differ · Studio (2s ago) vs Mini (6s ago)"),
        "list mode must surface Reports differ with both sources and ages: {list_reported}"
    );
    assert!(
        list_reported.contains("Studio · 2s ago: Direct · QUIC · Backup ready · Relay · QUIC"),
        "list mode must preserve Studio's complete account: {list_reported}"
    );
    assert!(
        list_reported.contains("Mini · 6s ago: Relay · QUIC · WebSocket on reporter · No backup"),
        "list mode must preserve Mini's complete account without splicing: {list_reported}"
    );
    assert!(
        rt.find(&format!(
            "network-map-list-remote-conn-remote:{STUDIO_FP}:out:{MINI_FP}-c1"
        ))
        .is_some(),
        "canonical reconciled Studio -> Mini row must be present in list mode"
    );
    assert!(
        rt.find(&format!(
            "network-map-list-remote-conn-remote:{MINI_FP}:in:{STUDIO_FP}-c9"
        ))
        .is_none(),
        "absorbed duplicate Mini -> Studio report must not produce a second row in list mode"
    );
    rt.update(|w, _| {
        if let Some(map) = w.network_map.window_mut(&MapTarget::InPlace) {
            map.presentation = MapPresentation::Graph;
        }
    });
    rt.frame(1.0 / 60.0);

    // 4. Loss of Studio (stale) withdraws Studio's live claims while preserving
    //    Mini's independent observation without implying disconnection.
    let studio_lost = RemoteNetworkTopologySnapshot {
        server_epoch: 1,
        revision: 4,
        coverage: vec![
            ReporterCoverage {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: "Studio".to_owned(),
                state: ReporterCoverageState::Stale,
                disclosed_relationship_count: 0,
                stale: true,
                delayed: false,
                last_progress_age_ms: Some(32_000),
                expires_in_ms: Some(28_000),
            },
            ReporterCoverage {
                reporter_fingerprint: MINI_FP.to_owned(),
                reporter_name: "Mini".to_owned(),
                state: ReporterCoverageState::Reporting,
                disclosed_relationship_count: 1,
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(1_000),
                expires_in_ms: None,
            },
        ],
        reports: vec![
            RemoteTopologyReport {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: "Studio".to_owned(),
                stale: true,
                delayed: false,
                last_progress_age_ms: Some(32_000),
                history_gap: false,
                relationships: Vec::new(),
            },
            RemoteTopologyReport {
                reporter_fingerprint: MINI_FP.to_owned(),
                reporter_name: "Mini".to_owned(),
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(1_000),
                history_gap: false,
                relationships: vec![DisclosedRelationship {
                    direction: DisclosedDirection::Incoming,
                    peer_fingerprint: STUDIO_FP.to_owned(),
                    peer_name: "Studio".to_owned(),
                    connectivity: DisclosedConnectivity::Connected,
                    connections: vec![DisclosedConnection {
                        connection_id: "c9".to_owned(),
                        correlation_id: Some(CORR_ID.to_owned()),
                        state: DisclosedConnectionState::Active,
                        primary: Some(DisclosedPath {
                            path_id: "p9".to_owned(),
                            kind: DisclosedPathKind::RelayQuic,
                            reporter_leg_carrier: Some(DisclosedRelayLegCarrier::WebSocket),
                            peer_leg_carrier: None,
                            latency: None,
                        }),
                        backups: Vec::new(),
                        backup_evidence: DisclosedBackupEvidence::Complete,
                        detail_ref: None,
                    }],
                    recent_changes: Vec::new(),
                    history_truncated: false,
                }],
            },
        ],
    };
    rt.update(|w, _| w.land_remote_topology_snapshot(studio_lost));
    rt.frame(1.0 / 60.0);

    let after_loss = rt.state.network_map.snapshot();
    let reconciled_after = after_loss
        .reconciled_pairing(STUDIO_FP, MINI_FP)
        .expect("Mini's independent observation must survive Studio going stale");
    assert_eq!(reconciled_after.exact_connection_count, Some(1));
    assert!(!reconciled_after.has_disagreement);
    assert_eq!(
        reconciled_after.connections[0]
            .primary_account()
            .source_name,
        "Mini"
    );
}

#[test]
fn reconciliation_prefers_local_evidence_and_retains_unmatched_accounts_without_exact_count() {
    use shaman_protocol::{
        BackupEvidence, BackupPathObservation, BackupPathState, ConnectionDirection,
        ConnectionWorkState, DisclosedBackupEvidence, DisclosedConnection,
        DisclosedConnectionState, DisclosedConnectivity, DisclosedDirection, DisclosedPath,
        DisclosedPathKind, DisclosedRelationship, LiveConnectionRecord, LocalConnectivitySnapshot,
        PathInstance, PathLatencyReading, PathLossReading, RelayLegCarrier,
        RemoteNetworkTopologySnapshot, RemoteTopologyReport, ReporterCoverage,
        ReporterCoverageState, ServingPathKind,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";
    const MINI_FP: &str = "bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000aaaa1111";
    const LOCAL_CORR: &str = "11223344556677889900aabbccddeeff";

    let mut rt = Opening::new().os(Form::Dark).open().rt;
    crate::testing::pose(&mut rt, "network-map-remote-topology");

    let own_fp = rt
        .state
        .network_map
        .snapshot()
        .this_machine
        .fingerprint
        .clone()
        .expect("local fingerprint posed");

    // 1. Local outgoing connection This machine -> Studio positively matches
    //    Studio's incoming report, but Studio disagrees (and has a newer age).
    //    Local evidence MUST take precedence while exposing Reports differ.
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 20,
            remotes: Vec::new(),
            connections: vec![LiveConnectionRecord {
                connection_id: "conn-out-1".to_owned(),
                correlation_id: Some(LOCAL_CORR.to_owned()),
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance {
                    path_id: "path-out-1-r1".to_owned(),
                    kind: ServingPathKind::DirectQuic,
                    this_device_carrier: None,
                    remote_carrier: None,
                    last_response_age_ms: Some(4_000),
                    latency: PathLatencyReading::Unavailable,
                    loss: PathLossReading::Unavailable,
                    traffic_counters: None,
                    tailscale_match: None,
                }),
                backups: vec![BackupPathObservation {
                    path_id: "path-out-1-r2".to_owned(),
                    kind: ServingPathKind::RelayQuic,
                    this_device_carrier: Some(RelayLegCarrier::Udp),
                    remote_carrier: None,
                    state: BackupPathState::Ready,
                    last_validation_age_ms: Some(4_000),
                    latency: PathLatencyReading::Unavailable,
                }],
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: Vec::new(),
                missing_evidence: Vec::new(),
            }],
            incoming_history: Vec::new(),
            ..Default::default()
        });
        w.land_remote_topology_snapshot(RemoteNetworkTopologySnapshot {
            server_epoch: 1,
            revision: 20,
            coverage: vec![
                ReporterCoverage {
                    reporter_fingerprint: STUDIO_FP.to_owned(),
                    reporter_name: "Studio".to_owned(),
                    state: ReporterCoverageState::Reporting,
                    disclosed_relationship_count: 2,
                    stale: false,
                    delayed: false,
                    last_progress_age_ms: Some(500),
                    expires_in_ms: None,
                },
                ReporterCoverage {
                    reporter_fingerprint: MINI_FP.to_owned(),
                    reporter_name: "Mini".to_owned(),
                    state: ReporterCoverageState::Reporting,
                    disclosed_relationship_count: 1,
                    stale: false,
                    delayed: false,
                    last_progress_age_ms: Some(500),
                    expires_in_ms: None,
                },
            ],
            reports: vec![
                RemoteTopologyReport {
                    reporter_fingerprint: STUDIO_FP.to_owned(),
                    reporter_name: "Studio".to_owned(),
                    stale: false,
                    delayed: false,
                    last_progress_age_ms: Some(500),
                    history_gap: false,
                    relationships: vec![
                        // Matches local This machine -> Studio via LOCAL_CORR, but disagrees.
                        DisclosedRelationship {
                            direction: DisclosedDirection::Incoming,
                            peer_fingerprint: own_fp.clone(),
                            peer_name: "Mac".to_owned(),
                            connectivity: DisclosedConnectivity::Connected,
                            connections: vec![DisclosedConnection {
                                connection_id: "c1".to_owned(),
                                correlation_id: Some(LOCAL_CORR.to_owned()),
                                state: DisclosedConnectionState::Active,
                                primary: Some(DisclosedPath {
                                    path_id: "p1".to_owned(),
                                    kind: DisclosedPathKind::RelayQuic,
                                    reporter_leg_carrier: None,
                                    peer_leg_carrier: None,
                                    latency: None,
                                }),
                                backups: Vec::new(),
                                backup_evidence: DisclosedBackupEvidence::Complete,
                                detail_ref: None,
                            }],
                            recent_changes: Vec::new(),
                            history_truncated: false,
                        },
                        // Unmatched Studio -> Mini (missing correlation_id, e.g. older build).
                        DisclosedRelationship {
                            direction: DisclosedDirection::Outgoing,
                            peer_fingerprint: MINI_FP.to_owned(),
                            peer_name: "Mini".to_owned(),
                            connectivity: DisclosedConnectivity::Connected,
                            connections: vec![DisclosedConnection {
                                connection_id: "c2".to_owned(),
                                correlation_id: None,
                                state: DisclosedConnectionState::Active,
                                primary: Some(DisclosedPath {
                                    path_id: "p2".to_owned(),
                                    kind: DisclosedPathKind::DirectQuic,
                                    reporter_leg_carrier: None,
                                    peer_leg_carrier: None,
                                    latency: None,
                                }),
                                backups: Vec::new(),
                                backup_evidence: DisclosedBackupEvidence::Complete,
                                detail_ref: None,
                            }],
                            recent_changes: Vec::new(),
                            history_truncated: false,
                        },
                    ],
                },
                RemoteTopologyReport {
                    reporter_fingerprint: MINI_FP.to_owned(),
                    reporter_name: "Mini".to_owned(),
                    stale: false,
                    delayed: false,
                    last_progress_age_ms: Some(500),
                    history_gap: false,
                    relationships: vec![
                        // Same path kind and same age as Studio's report, but no positive match!
                        DisclosedRelationship {
                            direction: DisclosedDirection::Incoming,
                            peer_fingerprint: STUDIO_FP.to_owned(),
                            peer_name: "Studio".to_owned(),
                            connectivity: DisclosedConnectivity::Connected,
                            connections: vec![DisclosedConnection {
                                connection_id: "c2".to_owned(),
                                correlation_id: Some("fedcba9876543210fedcba9876543210".to_owned()),
                                state: DisclosedConnectionState::Active,
                                primary: Some(DisclosedPath {
                                    path_id: "p2".to_owned(),
                                    kind: DisclosedPathKind::DirectQuic,
                                    reporter_leg_carrier: None,
                                    peer_leg_carrier: None,
                                    latency: None,
                                }),
                                backups: Vec::new(),
                                backup_evidence: DisclosedBackupEvidence::Complete,
                                detail_ref: None,
                            }],
                            recent_changes: Vec::new(),
                            history_truncated: false,
                        },
                    ],
                },
            ],
        });
        let snap = w.network_map.snapshot().clone();
        if let Some(map) = w.network_map.window_mut(&MapTarget::InPlace) {
            map.select(
                MapSelection::Connection {
                    fingerprint: STUDIO_FP.to_owned(),
                    direction: ConnectionDirection::Outgoing,
                    pairing_key: "Studio".to_owned(),
                    connection_id: "conn-out-1".to_owned(),
                },
                &snap,
            );
        }
    });
    rt.frame(1.0 / 60.0);

    // Local inspector prefers local Direct · QUIC and exposes Reports differ + both sources.
    let local_inspector = collect_all_text(&rt, MAP_INSPECTOR_KEY);
    assert!(
        local_inspector.contains("Direct · QUIC"),
        "local primary path must take precedence: {local_inspector}"
    );
    assert!(
        local_inspector.contains("Reports differ"),
        "disagreement with Studio must be exposed on local connection: {local_inspector}"
    );
    assert!(
        local_inspector.contains("Showing this machine's observation"),
        "local precedence note must be shown: {local_inspector}"
    );
    assert!(
        local_inspector.contains("This machine · just now")
            && local_inspector.contains("Studio · just now"),
        "local observation age must reflect local snapshot (just now, not 4s idle response age) alongside Studio's age: {local_inspector}"
    );

    // List mode also shows reconciled status on local connections and unmatched note on Studio -> Mini.
    rt.update(|w, _| {
        if let Some(map) = w.network_map.window_mut(&MapTarget::InPlace) {
            map.presentation = MapPresentation::List;
        }
    });
    rt.frame(1.0 / 60.0);
    let local_row_text = collect_all_text(&rt, &super::view::list_connection_key("conn-out-1"));
    assert!(
        local_row_text.contains("Reports differ · This machine (just now) vs Studio (just now)"),
        "list mode local connection row must show Reports differ with both sources and ages: {local_row_text}"
    );
    let list_reported = collect_all_text(&rt, super::view::MAP_LIST_REPORTED_KEY);
    assert!(
        list_reported.contains("combined count cannot be confirmed"),
        "list mode must show unmatched note for Studio -> Mini without claiming an exact combined count: {list_reported}"
    );
    assert!(
        !list_reported.contains("Mac → Studio"),
        "matched incoming report for local connection must be absorbed and not duplicated in list mode: {list_reported}"
    );
    rt.update(|w, _| {
        if let Some(map) = w.network_map.window_mut(&MapTarget::InPlace) {
            map.presentation = MapPresentation::Graph;
        }
    });
    rt.frame(1.0 / 60.0);

    // Unmatched Studio -> Mini accounts are retained separately without claiming an exact count.
    {
        let snap = rt.state.network_map.snapshot();
        let unmatched = snap
            .reconciled_pairing(STUDIO_FP, MINI_FP)
            .expect("unmatched Studio -> Mini pairing exists");
        assert_eq!(unmatched.exact_connection_count, None);
        assert_eq!(unmatched.connections.len(), 2);
        assert!(unmatched.connections.iter().all(|c| !c.is_matched()));
    }

    // Selecting Studio's unmatched relationship displays the honest no-exact-count note.
    rt.update(|w, _| {
        let snap = w.network_map.snapshot().clone();
        if let Some(map) = w.network_map.window_mut(&MapTarget::InPlace) {
            map.select(
                MapSelection::ReportedRelationship {
                    reporter_fingerprint: STUDIO_FP.to_owned(),
                    direction: DisclosedDirection::Outgoing,
                    peer_fingerprint: MINI_FP.to_owned(),
                },
                &snap,
            );
        }
    });
    rt.frame(1.0 / 60.0);
    let unmatched_inspector = collect_all_text(&rt, MAP_INSPECTOR_KEY);
    assert!(
        unmatched_inspector.contains("combined count cannot be confirmed"),
        "unmatched overlapping reports must avoid claiming an exact combined count: {unmatched_inspector}"
    );
}

#[test]
fn remote_connection_details_reveal_on_click_copy_redacted_and_release_on_leave_back_late_reply_and_last_window()
 {
    use shaman_protocol::{
        DisclosedAddress, DisclosedAddressKind, DisclosedAddressSource, DisclosedBackupEvidence,
        DisclosedBackupPathDetail, DisclosedBackupState, DisclosedConnection,
        DisclosedConnectionDetail, DisclosedConnectionState, DisclosedConnectivity,
        DisclosedDirection, DisclosedInterface, DisclosedInterfaceKind, DisclosedLatencyState,
        DisclosedObservationKind, DisclosedOptionalObservation, DisclosedPath, DisclosedPathDetail,
        DisclosedPathKind, DisclosedRelationship, DisclosedRelayLegCarrier,
        RemoteConnectionDetailResponse, RemoteConnectionDetailStatus,
        RemoteNetworkTopologySnapshot, RemoteTopologyReport, ReporterCoverage,
        ReporterCoverageState,
    };

    const STUDIO_FP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const IPHONE_FP: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

    let opened = Opening::new().open();
    let mut rt = opened.rt;
    let copied_log = opened.recorded.copied;
    let mut asks = crate::testing::running(&mut rt);

    crate::testing::pose(&mut rt, "network-map-remote-handoff");
    rt.frame(1.0 / 60.0);

    // 1. Before clicking "Show network details": no identifying details shown,
    //    and zero FetchRemoteConnectionDetails requests emitted automatically.
    assert!(rt.find(view::MAP_REMOTE_DETAILS_KEY).is_none());
    let before_text = collect_all_text(&rt, view::MAP_INSPECTOR_KEY);
    assert!(!before_text.contains("relay.shaman.example"));
    assert!(!before_text.contains("en0"));
    assert!(!before_text.contains("StudioOffice"));
    assert!(
        crate::testing::asked(&mut asks).into_iter().all(|ask| {
            !matches!(
                ask,
                crate::run::Ask::Own(
                    crate::run::own::OwnRequest::FetchRemoteConnectionDetails { .. }
                )
            )
        }),
        "must not fetch remote details before explicit reveal"
    );

    // 2. Click "Show network details": emits exactly one FetchRemoteConnectionDetails
    //    and shows loading status.
    press(&mut rt, view::MAP_NETWORK_DETAILS_TOGGLE_KEY);
    let emitted = crate::testing::asked(&mut asks);
    let req_id_1 = emitted
        .into_iter()
        .find_map(|ask| match ask {
            crate::run::Ask::Own(crate::run::own::OwnRequest::FetchRemoteConnectionDetails {
                request_id,
                request,
            }) => {
                assert_eq!(request.reporter_fingerprint, STUDIO_FP);
                assert_eq!(request.direction, DisclosedDirection::Incoming);
                assert_eq!(request.peer_fingerprint, IPHONE_FP);
                assert_eq!(request.connection_id, "remote-conn-1");
                Some(request_id)
            }
            _ => None,
        })
        .expect("explicit reveal must emit FetchRemoteConnectionDetails");
    assert!(rt.find(view::MAP_REMOTE_DETAILS_STATUS_KEY).is_some());

    let sample_detail = DisclosedConnectionDetail {
        reporter_fingerprint: STUDIO_FP.to_owned(),
        reporter_name: Some("Studio".to_owned()),
        direction: DisclosedDirection::Incoming,
        peer_fingerprint: IPHONE_FP.to_owned(),
        peer_name: "iPhone".to_owned(),
        connection_id: "remote-conn-1".to_owned(),
        state: DisclosedConnectionState::Active,
        primary: Some(DisclosedPathDetail {
            path_id: "relay-1".to_owned(),
            kind: DisclosedPathKind::RelayQuic,
            reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
            peer_leg_carrier: Some(DisclosedRelayLegCarrier::WebSocket),
            last_response_age_ms: Some(1_800),
            latency_state: DisclosedLatencyState::Measured,
            latency_ms: Some(28),
        }),
        backups: vec![DisclosedBackupPathDetail {
            path_id: "direct-1".to_owned(),
            kind: DisclosedPathKind::DirectQuic,
            reporter_leg_carrier: None,
            peer_leg_carrier: None,
            state: DisclosedBackupState::AwaitingValidation,
            last_validation_age_ms: None,
            latency_state: DisclosedLatencyState::AwaitingMeasurement,
            latency_ms: None,
        }],
        backup_evidence: DisclosedBackupEvidence::Complete,
        addresses: vec![DisclosedAddress {
            kind: DisclosedAddressKind::Relay,
            value: "https://relay.shaman.example".to_owned(),
            source: DisclosedAddressSource::OfferedWay,
        }],
        interfaces: vec![DisclosedInterface {
            interface_name: Some("en0".to_owned()),
            interface_index: Some(4),
            kind: DisclosedInterfaceKind::Wifi,
            detail: Some("802.11 wireless".to_owned()),
        }],
        observations: vec![DisclosedOptionalObservation {
            kind: DisclosedObservationKind::LocalDiscovery,
            attribution: "Reported by Studio · Local discovery".to_owned(),
            value: "Observed passively on 1 local interface".to_owned(),
        }],
        next_detail_ref: None,
    };

    // 3. Deliver the reply: addresses, interfaces, relay legs, latency, and
    //    attributed observations appear.
    rt.update(|w, _| {
        w.land_remote_connection_details(
            req_id_1,
            RemoteConnectionDetailResponse {
                status: RemoteConnectionDetailStatus::Loaded,
                detail: Some(sample_detail.clone()),
            },
        );
    });
    rt.frame(1.0 / 60.0);
    let revealed_text = collect_all_text(&rt, view::MAP_REMOTE_DETAILS_KEY);
    assert!(revealed_text.contains("https://relay.shaman.example"));
    assert!(revealed_text.contains("Offered way"));
    assert!(revealed_text.contains("en0"));
    assert!(revealed_text.contains("802.11 wireless"));
    assert!(revealed_text.contains("28 ms"));
    assert!(revealed_text.contains("Last response 1s ago"));
    assert!(
        !revealed_text.contains("ago ago"),
        "elapsed age must not double 'ago': {revealed_text}"
    );
    assert!(revealed_text.contains("Reported by Studio · Local discovery"));

    // 4. Copy diagnostics while revealed: strict redacted allowlist excludes
    //    all addresses, interfaces, names, and fingerprints.
    press(&mut rt, view::MAP_COPY_DIAGNOSTICS_KEY);
    let copied = copied_log
        .borrow()
        .last()
        .cloned()
        .expect("copied redacted diagnostics");
    assert!(copied.contains("Relay · QUIC"));
    assert!(copied.contains("UDP on reporter"));
    assert!(copied.contains("WebSocket on peer"));
    assert!(copied.contains("28 ms"));
    for forbidden in [
        "relay.shaman.example",
        "en0",
        "StudioOffice",
        "Studio",
        "iPhone",
        STUDIO_FP,
        IPHONE_FP,
    ] {
        assert!(
            !copied.contains(forbidden),
            "copied diagnostics leaked {forbidden:?}:\n{copied}"
        );
    }

    // 5. Leaving inspection via parent relationship + pressing Back must NOT
    //    restore revealed details.
    press(&mut rt, "network-map-inspect-parent-reported-relationship");
    assert!(rt.find(view::MAP_REMOTE_DETAILS_KEY).is_none());
    rt.update(|w, tx| {
        w.network_map_step_back(&MapTarget::InPlace, tx);
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find(view::MAP_REMOTE_DETAILS_KEY).is_none(),
        "Back navigation must not restore revealed remote details"
    );

    // 6. Late reply after hiding details is discarded completely.
    press(&mut rt, view::MAP_NETWORK_DETAILS_TOGGLE_KEY);
    let req_id_2 = crate::testing::asked(&mut asks)
        .into_iter()
        .find_map(|ask| match ask {
            crate::run::Ask::Own(crate::run::own::OwnRequest::FetchRemoteConnectionDetails {
                request_id,
                ..
            }) => Some(request_id),
            _ => None,
        })
        .expect("second reveal request");
    // Hide before reply arrives.
    press(&mut rt, view::MAP_NETWORK_DETAILS_TOGGLE_KEY);
    rt.update(|w, _| {
        w.land_remote_connection_details(
            req_id_2,
            RemoteConnectionDetailResponse {
                status: RemoteConnectionDetailStatus::Loaded,
                detail: Some(sample_detail.clone()),
            },
        );
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find(view::MAP_REMOTE_DETAILS_KEY).is_none(),
        "late reply after hiding must not restore revealed details"
    );

    // 7. Replacement connection invalidates in-flight reveal and drops late reply.
    press(&mut rt, view::MAP_NETWORK_DETAILS_TOGGLE_KEY);
    let req_id_3 = crate::testing::asked(&mut asks)
        .into_iter()
        .find_map(|ask| match ask {
            crate::run::Ask::Own(crate::run::own::OwnRequest::FetchRemoteConnectionDetails {
                request_id,
                ..
            }) => Some(request_id),
            _ => None,
        })
        .expect("third reveal request");
    rt.update(|w, _| {
        w.land_remote_topology_snapshot(RemoteNetworkTopologySnapshot {
            server_epoch: 1,
            revision: 99,
            coverage: vec![ReporterCoverage {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: "Studio".to_owned(),
                state: ReporterCoverageState::Reporting,
                disclosed_relationship_count: 1,
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(10),
                expires_in_ms: None,
            }],
            reports: vec![RemoteTopologyReport {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: "Studio".to_owned(),
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(10),
                relationships: vec![DisclosedRelationship {
                    direction: DisclosedDirection::Incoming,
                    peer_fingerprint: IPHONE_FP.to_owned(),
                    peer_name: "iPhone".to_owned(),
                    connectivity: DisclosedConnectivity::Connected,
                    connections: vec![DisclosedConnection {
                        connection_id: "remote-conn-2".to_owned(),
                        correlation_id: None,
                        state: DisclosedConnectionState::Active,
                        primary: Some(DisclosedPath {
                            path_id: "direct-2".to_owned(),
                            kind: DisclosedPathKind::DirectQuic,
                            reporter_leg_carrier: None,
                            peer_leg_carrier: None,
                            latency: None,
                        }),
                        backups: Vec::new(),
                        backup_evidence: DisclosedBackupEvidence::Complete,
                        detail_ref: None,
                    }],
                    recent_changes: Vec::new(),
                    history_truncated: false,
                }],
                history_gap: false,
            }],
        });
        w.land_remote_connection_details(
            req_id_3,
            RemoteConnectionDetailResponse {
                status: RemoteConnectionDetailStatus::Loaded,
                detail: Some(sample_detail.clone()),
            },
        );
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find(view::MAP_REMOTE_DETAILS_KEY).is_none(),
        "late reply after connection replacement must be dropped"
    );

    // 8. Stream loss immediately clears revealed details, and last-window close
    //    clears remote topology and rejects late replies.
    rt.update(|w, _| w.reset_remote_topology_epoch());
    crate::testing::pose(&mut rt, "network-map-remote-details-revealed");
    rt.frame(1.0 / 60.0);
    assert!(rt.find(view::MAP_REMOTE_DETAILS_KEY).is_some());
    rt.update(|w, _| w.land_remote_topology_stream_lost());
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find(view::MAP_REMOTE_DETAILS_KEY).is_none(),
        "stream loss must release revealed details immediately"
    );

    rt.update(|w, _| w.reset_remote_topology_epoch());
    crate::testing::pose(&mut rt, "network-map-remote-handoff");
    rt.frame(1.0 / 60.0);
    press(&mut rt, view::MAP_NETWORK_DETAILS_TOGGLE_KEY);
    let req_id_4 = crate::testing::asked(&mut asks)
        .into_iter()
        .find_map(|ask| match ask {
            crate::run::Ask::Own(crate::run::own::OwnRequest::FetchRemoteConnectionDetails {
                request_id,
                ..
            }) => Some(request_id),
            _ => None,
        })
        .expect("fourth reveal request");
    rt.update(|w, tx| {
        w.close_network_map(tx);
        w.land_remote_connection_details(
            req_id_4,
            RemoteConnectionDetailResponse {
                status: RemoteConnectionDetailStatus::Loaded,
                detail: Some(sample_detail),
            },
        );
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.network_map.any_open());
    assert!(
        rt.state
            .network_map
            .snapshot()
            .reported_relationships
            .is_empty()
    );
}

#[test]
fn remote_connection_details_scenes_render_revealed_and_unavailable_states() {
    let mut rt = Opening::new().open().rt;

    crate::testing::pose(&mut rt, "network-map-remote-details-revealed");
    rt.frame(1.0 / 60.0);
    let revealed = collect_all_text(&rt, view::MAP_REMOTE_DETAILS_KEY);
    assert!(revealed.contains("https://relay.shaman.example"));
    assert!(revealed.contains("en0"));
    assert!(revealed.contains("Reported by Studio · Local discovery"));

    crate::testing::pose(&mut rt, "network-map-remote-details-unavailable");
    rt.frame(1.0 / 60.0);
    let status = collect_all_text(&rt, view::MAP_REMOTE_DETAILS_STATUS_KEY);
    assert!(status.contains("no longer available"));
    assert!(!status.to_ascii_lowercase().contains("version"));
    assert!(!status.to_ascii_lowercase().contains("floor"));
}

#[test]
fn remote_connection_details_invalidate_on_path_handoff_and_match_backups_by_path_id() {
    use shaman_protocol::{
        DisclosedBackupEvidence, DisclosedBackupPath, DisclosedBackupPathDetail,
        DisclosedBackupState, DisclosedConnection, DisclosedConnectionDetail,
        DisclosedConnectionState, DisclosedConnectivity, DisclosedDirection, DisclosedLatencyState,
        DisclosedPath, DisclosedPathDetail, DisclosedPathKind, DisclosedRelationship,
        DisclosedRelayLegCarrier, RemoteNetworkTopologySnapshot, RemoteTopologyReport,
        ReporterCoverage, ReporterCoverageState,
    };

    const STUDIO_FP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const IPHONE_FP: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

    // Part A: Path handoff (Direct QUIC -> Relay QUIC on the SAME connection_id)
    // must immediately invalidate previously revealed details so stale latency
    // is never paired with the new primary in the inspector or copied diagnostics.
    let opened = Opening::new().open();
    let mut rt = opened.rt;
    let copied_log = opened.recorded.copied;
    crate::testing::pose(&mut rt, "network-map-remote-handoff");
    rt.update(|w, _| {
        w.reset_remote_topology_epoch();
        w.land_remote_topology_snapshot(RemoteNetworkTopologySnapshot {
            server_epoch: 2,
            revision: 1,
            coverage: vec![ReporterCoverage {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: "Studio".to_owned(),
                state: ReporterCoverageState::Reporting,
                disclosed_relationship_count: 1,
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(10),
                expires_in_ms: None,
            }],
            reports: vec![RemoteTopologyReport {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: "Studio".to_owned(),
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(10),
                relationships: vec![DisclosedRelationship {
                    direction: DisclosedDirection::Incoming,
                    peer_fingerprint: IPHONE_FP.to_owned(),
                    peer_name: "iPhone".to_owned(),
                    connectivity: DisclosedConnectivity::Connected,
                    connections: vec![DisclosedConnection {
                        connection_id: "remote-conn-1".to_owned(),
                        correlation_id: None,
                        state: DisclosedConnectionState::Active,
                        primary: Some(DisclosedPath {
                            path_id: "direct-1".to_owned(),
                            kind: DisclosedPathKind::DirectQuic,
                            reporter_leg_carrier: None,
                            peer_leg_carrier: None,
                            latency: None,
                        }),
                        backups: vec![DisclosedBackupPath {
                            path_id: "relay-1".to_owned(),
                            kind: DisclosedPathKind::RelayQuic,
                            reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
                            peer_leg_carrier: Some(DisclosedRelayLegCarrier::WebSocket),
                            state: DisclosedBackupState::Ready,
                            latency: None,
                        }],
                        backup_evidence: DisclosedBackupEvidence::Complete,
                        detail_ref: None,
                    }],
                    recent_changes: Vec::new(),
                    history_truncated: false,
                }],
                history_gap: false,
            }],
        });
        let snap = w.network_map.snapshot().clone();
        w.network_map
            .window_mut(&MapTarget::InPlace)
            .unwrap()
            .select(
                MapSelection::ReportedConnection {
                    reporter_fingerprint: STUDIO_FP.to_owned(),
                    direction: DisclosedDirection::Incoming,
                    peer_fingerprint: IPHONE_FP.to_owned(),
                    connection_id: "remote-conn-1".to_owned(),
                },
                &snap,
            );
        w.network_map
            .pose_remote_connection_detail(DisclosedConnectionDetail {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: Some("Studio".to_owned()),
                direction: DisclosedDirection::Incoming,
                peer_fingerprint: IPHONE_FP.to_owned(),
                peer_name: "iPhone".to_owned(),
                connection_id: "remote-conn-1".to_owned(),
                state: DisclosedConnectionState::Active,
                primary: Some(DisclosedPathDetail {
                    path_id: "direct-1".to_owned(),
                    kind: DisclosedPathKind::DirectQuic,
                    reporter_leg_carrier: None,
                    peer_leg_carrier: None,
                    last_response_age_ms: Some(500),
                    latency_state: DisclosedLatencyState::Measured,
                    latency_ms: Some(9),
                }),
                backups: vec![DisclosedBackupPathDetail {
                    path_id: "relay-1".to_owned(),
                    kind: DisclosedPathKind::RelayQuic,
                    reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
                    peer_leg_carrier: Some(DisclosedRelayLegCarrier::WebSocket),
                    state: DisclosedBackupState::Ready,
                    last_validation_age_ms: Some(2_000),
                    latency_state: DisclosedLatencyState::Measured,
                    latency_ms: Some(41),
                }],
                backup_evidence: DisclosedBackupEvidence::Complete,
                addresses: Vec::new(),
                interfaces: Vec::new(),
                observations: Vec::new(),
                next_detail_ref: None,
            });
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find(view::MAP_REMOTE_DETAILS_KEY).is_some());

    // Now land a path handoff: relay-1 promoted to primary on the SAME remote-conn-1.
    rt.update(|w, _| {
        w.land_remote_topology_snapshot(RemoteNetworkTopologySnapshot {
            server_epoch: 2,
            revision: 2,
            coverage: vec![ReporterCoverage {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: "Studio".to_owned(),
                state: ReporterCoverageState::Reporting,
                disclosed_relationship_count: 1,
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(15),
                expires_in_ms: None,
            }],
            reports: vec![RemoteTopologyReport {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: "Studio".to_owned(),
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(15),
                relationships: vec![DisclosedRelationship {
                    direction: DisclosedDirection::Incoming,
                    peer_fingerprint: IPHONE_FP.to_owned(),
                    peer_name: "iPhone".to_owned(),
                    connectivity: DisclosedConnectivity::Connected,
                    connections: vec![DisclosedConnection {
                        connection_id: "remote-conn-1".to_owned(),
                        correlation_id: None,
                        state: DisclosedConnectionState::Active,
                        primary: Some(DisclosedPath {
                            path_id: "relay-1".to_owned(),
                            kind: DisclosedPathKind::RelayQuic,
                            reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
                            peer_leg_carrier: Some(DisclosedRelayLegCarrier::WebSocket),
                            latency: None,
                        }),
                        backups: Vec::new(),
                        backup_evidence: DisclosedBackupEvidence::Complete,
                        detail_ref: None,
                    }],
                    recent_changes: Vec::new(),
                    history_truncated: false,
                }],
                history_gap: false,
            }],
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find(view::MAP_REMOTE_DETAILS_KEY).is_none(),
        "path handoff must immediately invalidate revealed details"
    );
    press(&mut rt, view::MAP_COPY_DIAGNOSTICS_KEY);
    let copied_after_handoff = copied_log.borrow().last().cloned().unwrap();
    assert!(copied_after_handoff.contains("Relay · QUIC"));
    assert!(
        !copied_after_handoff.contains("9 ms"),
        "old primary latency must not be paired with handed-off primary:\n{copied_after_handoff}"
    );

    // Part B: Multiple backups match by disclosed path_id (never list index).
    let multi_conn = DisclosedConnection {
        connection_id: "c1".to_owned(),
        correlation_id: None,
        state: DisclosedConnectionState::Active,
        primary: Some(DisclosedPath {
            path_id: "p1".to_owned(),
            kind: DisclosedPathKind::DirectQuic,
            reporter_leg_carrier: None,
            peer_leg_carrier: None,
            latency: None,
        }),
        backups: vec![
            DisclosedBackupPath {
                path_id: "p-alpha".to_owned(),
                kind: DisclosedPathKind::RelayQuic,
                reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
                peer_leg_carrier: None,
                state: DisclosedBackupState::Ready,
                latency: None,
            },
            DisclosedBackupPath {
                path_id: "p-beta".to_owned(),
                kind: DisclosedPathKind::DirectTcp,
                reporter_leg_carrier: None,
                peer_leg_carrier: None,
                state: DisclosedBackupState::AwaitingValidation,
                latency: None,
            },
        ],
        backup_evidence: DisclosedBackupEvidence::Complete,
        detail_ref: None,
    };
    let reversed_detail = DisclosedConnectionDetail {
        reporter_fingerprint: STUDIO_FP.to_owned(),
        reporter_name: Some("Studio".to_owned()),
        direction: DisclosedDirection::Outgoing,
        peer_fingerprint: IPHONE_FP.to_owned(),
        peer_name: "iPhone".to_owned(),
        connection_id: "c1".to_owned(),
        state: DisclosedConnectionState::Active,
        primary: Some(DisclosedPathDetail {
            path_id: "p1".to_owned(),
            kind: DisclosedPathKind::DirectQuic,
            reporter_leg_carrier: None,
            peer_leg_carrier: None,
            last_response_age_ms: Some(1_000),
            latency_state: DisclosedLatencyState::Measured,
            latency_ms: Some(5),
        }),
        // Intentionally reversed order relative to `multi_conn.backups`.
        backups: vec![
            DisclosedBackupPathDetail {
                path_id: "p-beta".to_owned(),
                kind: DisclosedPathKind::DirectTcp,
                reporter_leg_carrier: None,
                peer_leg_carrier: None,
                state: DisclosedBackupState::AwaitingValidation,
                last_validation_age_ms: None,
                latency_state: DisclosedLatencyState::Measured,
                latency_ms: Some(47),
            },
            DisclosedBackupPathDetail {
                path_id: "p-alpha".to_owned(),
                kind: DisclosedPathKind::RelayQuic,
                reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
                peer_leg_carrier: None,
                state: DisclosedBackupState::Ready,
                last_validation_age_ms: Some(3_000),
                latency_state: DisclosedLatencyState::Measured,
                latency_ms: Some(11),
            },
        ],
        backup_evidence: DisclosedBackupEvidence::Complete,
        addresses: Vec::new(),
        interfaces: Vec::new(),
        observations: Vec::new(),
        next_detail_ref: None,
    };
    let formatted =
        shaman_client_model::network_topology::format_redacted_remote_connection_diagnostics(
            DisclosedDirection::Outgoing,
            &multi_conn,
            false,
            false,
            Some(500),
            Some(&reversed_detail),
        );
    assert!(
        formatted.contains("Backup 1: Ready · Relay · QUIC · UDP on reporter · latency 11 ms"),
        "Backup 1 (p-alpha) must match 11 ms by path_id:\n{formatted}"
    );
    assert!(
        formatted.contains("Backup 2: Awaiting validation · Direct · TCP · latency 47 ms"),
        "Backup 2 (p-beta) must match 47 ms by path_id:\n{formatted}"
    );
}

fn assert_no_overlapping_nodes(graph: &rune_kit::NodeGraphState) {
    let nodes = graph.nodes();
    for i in 0..nodes.len() {
        let a = &nodes[i];
        let ax0 = a.position[0];
        let ay0 = a.position[1];
        let ax1 = ax0 + a.size[0];
        let ay1 = ay0 + a.size[1];
        for b in &nodes[(i + 1)..] {
            let bx0 = b.position[0];
            let by0 = b.position[1];
            let bx1 = bx0 + b.size[0];
            let by1 = by0 + b.size[1];
            let overlaps = ax0 < bx1 && ax1 > bx0 && ay0 < by1 && ay1 > by0;
            assert!(
                !overlaps,
                "nodes '{}' ({ax0},{ay0}..{ax1},{ay1}) and '{}' ({bx0},{by0}..{bx1},{by1}) must not overlap",
                a.id.as_str(),
                b.id.as_str()
            );
        }
    }
}

fn assert_distinct_ports_per_side(graph: &rune_kit::NodeGraphState) {
    for node in graph.nodes() {
        let mut seen: Vec<(rune_kit::PortSide, i32)> = Vec::new();
        for port in &node.ports {
            let off_key = (port.offset.unwrap_or(0.5) * 1000.0).round() as i32;
            let entry = (port.side, off_key);
            assert!(
                !seen.contains(&entry),
                "node '{}' has duplicate port position {:?} on side {:?} (port '{}')",
                node.id.as_str(),
                port.offset,
                port.side,
                port.id.as_str()
            );
            seen.push(entry);
        }
    }
}

#[test]
fn crowded_layouts_5_26_at_1120x780_and_100_fit_locate_studio_follow_a_promotion_drag_reset_and_switch_to_list()
 {
    use super::model::{MapPresentation, MapSelection, RELAY_NODE_ID};
    use super::view::{
        MAP_CLEAR_FILTERS_KEY, MAP_FIT_KEY, MAP_LEGEND_KEY, MAP_RESET_KEY, MAP_SEARCH_KEY,
        MAP_SELECTION_HIDDEN_KEY,
    };
    use rune::{Key, KeyEvent, Mods};
    use rune_kit::EdgeStyle;
    use shaman_protocol::{
        BackupEvidence, ConnectionDirection, ConnectionWorkState, LiveConnectionRecord,
        LocalConnectivitySnapshot, PathInstance, PathLatencyReading, PathLossReading,
        RelayLegCarrier, ServingPathKind,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    // Exercise 5 machines, 26 machines at 1120 x 780 (by named scene), and 100 machines
    // (by named scene): zero overlapping cards and distinct ports/lanes on every node.
    for (count, scene_opt) in [
        (5usize, None),
        (26, Some("network-map-crowded-26")),
        (100, Some("network-map-crowded-100")),
    ] {
        let mut rt = Opening::new().open().rt;
        rt.set_viewport((1120.0, 780.0), 2.0);
        if let Some(scene_name) = scene_opt {
            crate::testing::pose(&mut rt, scene_name);
        } else {
            rt.update(|w, _| {
                crate::scenes::pose_network_map_crowded(w, count, MapPresentation::Graph);
            });
        }
        rt.frame(1.0 / 60.0);
        let map = rt
            .state
            .network_map
            .window(&MapTarget::InPlace)
            .expect("network map open");
        assert_eq!(rt.state.network_map.snapshot().machines.len(), count);
        assert_no_overlapping_nodes(&map.graph);
        assert_distinct_ports_per_side(&map.graph);
    }

    // Full viewer-boundary workflow at 26 machines on 1120 x 780:
    // Fit all -> locate Studio via search input -> follow A through promotion -> drag -> reset ->
    // switch to list via keyboard command.
    let mut rt = Opening::new().open().rt;
    rt.set_viewport((1120.0, 780.0), 2.0);
    crate::testing::pose(&mut rt, "network-map-crowded-26");
    rt.frame(1.0 / 60.0);

    // 1. Fit all and verify EVERY visible node lies inside the measured graph viewport bounds.
    press(&mut rt, MAP_FIT_KEY);
    rt.frame(1.0 / 60.0);
    {
        let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
        let cam = map.graph.camera();
        let [vw, vh] = map.viewport;
        assert!(
            cam.scale().is_finite() && cam.scale() > 0.0,
            "Fit all must produce a valid positive camera scale, got {}",
            cam.scale()
        );
        for node in map.graph.nodes() {
            let tl = cam.world_to_screen(node.position);
            let br = cam.world_to_screen([
                node.position[0] + node.size[0],
                node.position[1] + node.size[1],
            ]);
            assert!(
                tl[0] >= -2.0 && tl[1] >= -2.0 && br[0] <= vw + 2.0 && br[1] <= vh + 2.0,
                "Fit all must place node '{}' inside viewport {vw}x{vh}, got [{:.1},{:.1}..{:.1},{:.1}]",
                node.id.as_str(),
                tl[0],
                tl[1],
                br[0],
                br[1]
            );
        }
    }

    // 2. Locate Studio by focusing the search field and typing through the headless runtime.
    press(&mut rt, MAP_SEARCH_KEY);
    rt.frame(1.0 / 60.0);
    for ch in "Studio".chars() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    {
        let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
        let node_ids: Vec<&str> = map.graph.nodes().iter().map(|n| n.id.as_str()).collect();
        assert!(node_ids.contains(&STUDIO_FP), "search must locate Studio");
        assert!(
            node_ids.contains(&RELAY_NODE_ID),
            "search for relayed machine must retain necessary relay node"
        );
        assert_eq!(
            node_ids.len(),
            3,
            "search 'Studio' should show This machine, Shaman relay, and Studio only: {node_ids:?}"
        );
    }

    // Failure case: searching for a different machine hides the selected connection A and
    // surfaces the polite recovery banner with a one-press "Show selected" recovery control.
    press(&mut rt, MAP_CLEAR_FILTERS_KEY);
    rt.frame(1.0 / 60.0);
    press(&mut rt, MAP_SEARCH_KEY);
    rt.frame(1.0 / 60.0);
    for ch in "Forge".chars() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    assert!(
        rt.find(MAP_SELECTION_HIDDEN_KEY).is_some(),
        "hiding the selected item by search must show the selection-hidden recovery banner"
    );
    press(&mut rt, "network-map-selection-hidden-clear");
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find(MAP_SELECTION_HIDDEN_KEY).is_none(),
        "pressing Show selected must clear filters and recover visibility of the selected item"
    );

    let studio_pos_before_handoff = rt
        .state
        .network_map
        .window(&MapTarget::InPlace)
        .unwrap()
        .graph
        .world_position(&rune_kit::GraphNodeId::from(STUDIO_FP))
        .expect("Studio positioned");

    // 3. Follow A through promotion: promote Studio A from Direct QUIC to Shaman relay
    //    and remove its standby backup atomically while B stays direct and reverse stays idle.
    let mut updated_conns = rt.state.settings.serving.live_connections().to_vec();
    for conn in &mut updated_conns {
        if conn.peer_fingerprint == STUDIO_FP && conn.connection_id == "A" {
            conn.primary = Some(PathInstance {
                path_id: "studio-a-relay-promoted".to_owned(),
                kind: ServingPathKind::RelayQuic,
                this_device_carrier: Some(RelayLegCarrier::Udp),
                remote_carrier: Some(RelayLegCarrier::Udp),
                last_response_age_ms: Some(1_000),
                latency: PathLatencyReading::Measured {
                    smoothed_ms: 49,
                    sample_age_ms: 1_000,
                },
                loss: PathLossReading::Unavailable,
                traffic_counters: None,
                tailscale_match: None,
            });
            conn.backups.clear();
            conn.backup_evidence = BackupEvidence::Complete;
            conn.work_state = ConnectionWorkState::CarryingWork;
        }
    }
    let _ = updated_conns
        .iter()
        .find(|c: &&LiveConnectionRecord| c.connection_id == "A")
        .expect("connection A exists");
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 2,
            connections: updated_conns,
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);

    {
        let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
        assert_eq!(
            map.selection,
            MapSelection::Connection {
                fingerprint: STUDIO_FP.to_owned(),
                direction: ConnectionDirection::Outgoing,
                pairing_key: "Studio".to_owned(),
                connection_id: "A".to_owned(),
            },
            "promotion must keep A selected"
        );
        let studio_pos_after = map
            .graph
            .world_position(&rune_kit::GraphNodeId::from(STUDIO_FP))
            .expect("Studio still positioned");
        assert_eq!(
            studio_pos_before_handoff, studio_pos_after,
            "path promotion must never rearrange machine positions"
        );
        let edges = map.graph.edges();
        let leg_local = edges
            .iter()
            .find(|e| e.id.as_str() == format!("conn-leg:local:out:{STUDIO_FP}:Studio:A"))
            .expect("local relay leg for A must be traced");
        let leg_far = edges
            .iter()
            .find(|e| e.id.as_str() == format!("conn-leg:far:out:{STUDIO_FP}:Studio:A"))
            .expect("far relay leg for A must be traced");
        assert!(
            leg_local.label.as_deref().unwrap_or("").contains('A')
                && leg_far.label.as_deref().unwrap_or("").contains('A'),
            "both relay legs must carry connection A's reference"
        );
        assert!(
            !edges
                .iter()
                .any(|e| e.id.as_str().contains("backup") && e.id.as_str().contains(":A:")),
            "promoted A must no longer carry a standby backup edge"
        );
        let b_edge = edges
            .iter()
            .find(|e| e.id.as_str() == format!("conn:out:{STUDIO_FP}:Studio:B"))
            .expect("B must remain direct");
        assert_eq!(b_edge.style, EdgeStyle::Straight);
        let idle_rev = edges
            .iter()
            .find(|e| e.id.as_str() == format!("in:{STUDIO_FP}:peer-studio-idle"))
            .expect("reverse Studio pairing must remain idle");
        assert_eq!(
            idle_rev.style,
            EdgeStyle::Step,
            "idle pairing must use distinct stepped line style"
        );
        let stroke = |id: &rune_kit::GraphEdgeId| {
            map.graph
                .edge_stroke(id)
                .map(|stroke| stroke.dash().to_vec())
        };
        assert_eq!(
            stroke(&b_edge.id),
            Some(Vec::new()),
            "an active path is solid"
        );
        assert!(
            stroke(&idle_rev.id).is_some_and(|dash| !dash.is_empty()),
            "an idle pairing is dotted"
        );
    }

    // 4. Drag Studio -> manual position remembered -> Reset layout discards manual position
    //    while retaining selection on A.
    let dragged_pos = [420.0, -180.0];
    rt.update(|w, _| {
        let snap = w.network_map.snapshot().clone();
        if let Some(map) = w.network_map.window_mut(&MapTarget::InPlace) {
            map.record_node_position(STUDIO_FP, dragged_pos);
            map.rebuild_graph(&snap);
        }
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .graph
            .world_position(&rune_kit::GraphNodeId::from(STUDIO_FP)),
        Some(dragged_pos),
        "dragged position must be retained"
    );

    press(&mut rt, MAP_RESET_KEY);
    rt.frame(1.0 / 60.0);
    {
        let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
        assert_eq!(
            map.graph
                .world_position(&rune_kit::GraphNodeId::from(STUDIO_FP)),
            Some(studio_pos_before_handoff),
            "Reset layout must discard manual placement"
        );
        assert_eq!(
            map.selection,
            MapSelection::Connection {
                fingerprint: STUDIO_FP.to_owned(),
                direction: ConnectionDirection::Outgoing,
                pairing_key: "Studio".to_owned(),
                connection_id: "A".to_owned(),
            },
            "Reset layout must retain selection on A"
        );
    }

    // Non-colour legend is rendered in graph view.
    let legend = element(&rt, MAP_LEGEND_KEY);
    assert!(
        legend
            .label
            .as_deref()
            .unwrap_or("")
            .contains("solid = active")
            && legend
                .label
                .as_deref()
                .unwrap_or("")
                .contains("dashed curve = validated backup")
            && legend
                .label
                .as_deref()
                .unwrap_or("")
                .contains("dotted step = idle"),
        "graph must expose non-colour line-style legend"
    );

    // 5. Switch to list via viewer keyboard command ('l') without losing selection on A.
    rt.update(|w, tx| {
        assert!(w.handle_network_map_key(
            &KeyEvent {
                key: Key::Text("l".into()),
                mods: Mods::default(),
            },
            tx
        ));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .presentation,
        MapPresentation::List
    );
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        MapSelection::Connection {
            fingerprint: STUDIO_FP.to_owned(),
            direction: ConnectionDirection::Outgoing,
            pairing_key: "Studio".to_owned(),
            connection_id: "A".to_owned(),
        },
        "switching to list must preserve selection on A"
    );
    let row_a = element(&rt, &super::view::list_connection_key("A"));
    let spoken = row_a.label.as_deref().unwrap_or("");
    assert!(
        spoken.contains("This machine to Studio. Connection A.")
            && spoken.contains("49 milliseconds"),
        "list row must expose structured spoken equivalent for A: {spoken}"
    );
}

#[test]
fn crowded_aggregation_counts_per_direction_excludes_selected_connection_and_traces_both_relay_legs()
 {
    use super::model::{MapSelection, NetworkMapWindow};
    use shaman_protocol::{
        BackupEvidence, ConnectionDirection, LocalConnectivitySnapshot, PathInstance,
        PathLatencyReading, PathLossReading, RelayLegCarrier, ServingPathKind,
    };

    let forge_fp = format!("{:064x}", 1usize);
    let mut rt = Opening::new().open().rt;
    rt.set_viewport((1120.0, 780.0), 2.0);
    crate::testing::pose(&mut rt, "network-map-crowded-26");
    rt.frame(1.0 / 60.0);

    // Initially Studio A is selected, so unselected Forge (3 connections, 2 ready backups)
    // is aggregated per direction with known counts.
    {
        let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
        let agg = map
            .graph
            .edges()
            .iter()
            .find(|e| e.id.as_str() == format!("agg:out:{forge_fp}:Forge"))
            .expect("unselected Forge in crowded map should aggregate outgoing direction");
        assert_eq!(
            agg.label.as_deref(),
            Some("→ 3 connections · 2 backups"),
            "aggregate label must report exact known per-direction counts"
        );
        // Clicking the aggregate edge maps back to Forge's Outgoing pairing.
        let decoded = NetworkMapWindow::selection_from_edge_id(
            agg.id.as_str(),
            rt.state.network_map.snapshot(),
        );
        assert_eq!(
            decoded,
            Some(MapSelection::Outgoing {
                fingerprint: forge_fp.clone(),
                alias: "Forge".to_owned(),
            })
        );
    }

    // Incomplete backup evidence on any connection in an aggregated direction must NOT print
    // a known backup count as if complete (#1284).
    let mut incomplete_conns = rt.state.settings.serving.live_connections().to_vec();
    for c in &mut incomplete_conns {
        if c.peer_fingerprint == forge_fp && c.connection_id == "c-1-2" {
            c.backup_evidence = BackupEvidence::Incomplete;
        }
    }
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 2,
            connections: incomplete_conns,
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    {
        let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
        let agg = map
            .graph
            .edges()
            .iter()
            .find(|e| e.id.as_str() == format!("agg:out:{forge_fp}:Forge"))
            .expect("Forge aggregate edge exists");
        assert_eq!(
            agg.label.as_deref(),
            Some("→ 3 connections · backups unknown"),
            "incomplete backup evidence must report backups unknown rather than a partial count"
        );
    }

    // Restore complete backup evidence, promote Forge's c-1-0 (which has 1 of the 2 backups)
    // to relay, and select it.
    let mut conns = rt.state.settings.serving.live_connections().to_vec();
    for c in &mut conns {
        if c.peer_fingerprint == forge_fp {
            c.backup_evidence = BackupEvidence::Complete;
        }
        if c.peer_fingerprint == forge_fp && c.connection_id == "c-1-0" {
            c.primary = Some(PathInstance {
                path_id: "forge-c0-relay".to_owned(),
                kind: ServingPathKind::RelayQuic,
                this_device_carrier: Some(RelayLegCarrier::Udp),
                remote_carrier: Some(RelayLegCarrier::Udp),
                last_response_age_ms: Some(1_000),
                latency: PathLatencyReading::Measured {
                    smoothed_ms: 42,
                    sample_age_ms: 1_000,
                },
                loss: PathLossReading::Unavailable,
                traffic_counters: None,
                tailscale_match: None,
            });
        }
    }
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 3,
            connections: conns,
            ..Default::default()
        });
        let snap = w.network_map.snapshot().clone();
        if let Some(map) = w.network_map.window_mut(&MapTarget::InPlace) {
            map.select(
                MapSelection::Connection {
                    fingerprint: forge_fp.clone(),
                    direction: ConnectionDirection::Outgoing,
                    pairing_key: "Forge".to_owned(),
                    connection_id: "c-1-0".to_owned(),
                },
                &snap,
            );
        }
    });
    rt.frame(1.0 / 60.0);

    // Selected c-1-0 is traced across BOTH relay legs AND excluded (along with its backup)
    // from the remaining aggregate count: 2 other connections · 1 backup.
    let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
    let edges = map.graph.edges();
    assert!(
        edges
            .iter()
            .any(|e| e.id.as_str() == format!("conn-leg:local:out:{forge_fp}:Forge:c-1-0"))
            && edges
                .iter()
                .any(|e| e.id.as_str() == format!("conn-leg:far:out:{forge_fp}:Forge:c-1-0")),
        "selected relayed connection c-1-0 must trace both relay legs"
    );
    let remaining_agg = edges
        .iter()
        .find(|e| e.id.as_str() == format!("agg:out:{forge_fp}:Forge"))
        .expect("remaining Forge connections must stay aggregated");
    assert_eq!(
        remaining_agg.label.as_deref(),
        Some("→ 2 other connections · 1 backup"),
        "aggregate count must exclude the selected connection and its backup"
    );
}

#[test]
fn extended_filters_zoom_back_forward_with_current_evidence_and_separate_windows() {
    use super::model::{MapFilter, MapSelection, RELAY_NODE_ID, SourceFilter, TransportFilter};
    use super::view::{
        MAP_ACTIVE_FILTERS_KEY, MAP_BACK_KEY, MAP_CLEAR_FILTERS_KEY, MAP_FILTER_BACKUP_READY_KEY,
        MAP_FILTER_DIRECT_KEY, MAP_FILTER_RELAYED_KEY, MAP_FORWARD_KEY, MAP_THIS_MACHINE_ONLY_KEY,
        MAP_ZOOM_IN_KEY, MAP_ZOOM_LABEL_KEY, MAP_ZOOM_OUT_KEY, filter_key, reporter_filter_key,
    };
    use shaman_protocol::{
        BackupEvidence, LocalConnectivitySnapshot, PathInstance, PathLatencyReading,
        PathLossReading, RelayLegCarrier, ServingPathKind,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    let mut rt = Opening::new().open().rt;
    rt.set_viewport((1280.0, 820.0), 2.0);
    crate::testing::pose(&mut rt, "network-map-remote-topology");
    rt.frame(1.0 / 60.0);

    // "This machine only" filters out reported-only machines in display without altering
    // the underlying remote topology snapshot or coverage.
    assert!(
        !rt.state
            .network_map
            .snapshot()
            .discovered_machines
            .is_empty(),
        "remote topology scene must have discovered machines"
    );
    let discovered_before = rt.state.network_map.snapshot().discovered_machines.len();
    press(&mut rt, MAP_THIS_MACHINE_ONLY_KEY);
    rt.frame(1.0 / 60.0);
    {
        let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
        assert_eq!(map.source_filter, SourceFilter::ThisMachineOnly);
        for d in &rt.state.network_map.snapshot().discovered_machines {
            assert!(
                !map.graph
                    .nodes()
                    .iter()
                    .any(|n| n.id.as_str() == d.fingerprint),
                "This machine only must hide discovered machines from display"
            );
        }
        assert_eq!(
            rt.state.network_map.snapshot().discovered_machines.len(),
            discovered_before,
            "This machine only must not clear remote topology subscriptions or state"
        );
    }

    // Selecting a specific reporting source (Studio) filters to Studio's reported scope.
    press(&mut rt, &reporter_filter_key(STUDIO_FP));
    rt.frame(1.0 / 60.0);
    {
        let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
        assert_eq!(
            map.source_filter,
            SourceFilter::Reporter(STUDIO_FP.to_owned())
        );
        let active_text = element(&rt, MAP_ACTIVE_FILTERS_KEY)
            .text
            .unwrap_or_default();
        assert!(
            active_text.contains("Source: Studio"),
            "active filter summary must name the selected reporter: {active_text}"
        );
    }
    press(&mut rt, MAP_CLEAR_FILTERS_KEY);
    rt.frame(1.0 / 60.0);
    assert!(
        !rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .has_active_filters()
    );

    // Composable filters on crowded 26-machine map: combine Connected + Relayed + Backup ready.
    crate::testing::pose(&mut rt, "network-map-crowded-26");
    rt.frame(1.0 / 60.0);

    press(&mut rt, &filter_key(MapFilter::Active));
    rt.frame(1.0 / 60.0);
    press(&mut rt, MAP_FILTER_RELAYED_KEY);
    rt.frame(1.0 / 60.0);
    press(&mut rt, MAP_FILTER_BACKUP_READY_KEY);
    rt.frame(1.0 / 60.0);
    {
        let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
        assert_eq!(map.filter, MapFilter::Active);
        assert_eq!(map.transport_filter, TransportFilter::Relayed);
        assert!(map.backup_ready_only);
        assert!(
            map.graph
                .nodes()
                .iter()
                .any(|n| n.id.as_str() == RELAY_NODE_ID),
            "Relayed filter must keep the necessary relay node"
        );
        let summary = element(&rt, MAP_ACTIVE_FILTERS_KEY)
            .text
            .unwrap_or_default();
        assert!(
            summary.contains("Connected")
                && summary.contains("Relayed")
                && summary.contains("Backup ready"),
            "composable filters must all appear active together: {summary}"
        );
    }

    press(&mut rt, MAP_FILTER_DIRECT_KEY);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .transport_filter,
        TransportFilter::Direct
    );

    press(&mut rt, MAP_CLEAR_FILTERS_KEY);
    rt.frame(1.0 / 60.0);
    assert!(
        !rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .has_active_filters()
    );

    // Zoom in and zoom out controls update scale and zoom readout.
    let initial_pct = rt
        .state
        .network_map
        .window(&MapTarget::InPlace)
        .unwrap()
        .zoom_percent();
    press(&mut rt, MAP_ZOOM_IN_KEY);
    rt.frame(1.0 / 60.0);
    let zoomed_in_pct = rt
        .state
        .network_map
        .window(&MapTarget::InPlace)
        .unwrap()
        .zoom_percent();
    assert!(zoomed_in_pct > initial_pct, "Zoom in must increase zoom %");
    let zoom_label = element(&rt, MAP_ZOOM_LABEL_KEY);
    assert_eq!(
        zoom_label.text.as_deref(),
        Some(format!("{zoomed_in_pct}%").as_str())
    );
    let zoomed_in_scale = rt
        .state
        .network_map
        .window(&MapTarget::InPlace)
        .unwrap()
        .graph
        .camera()
        .scale();
    press(&mut rt, MAP_ZOOM_OUT_KEY);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .zoom_percent()
            < zoomed_in_pct
    );

    // Zoom back in on Studio A, navigate to ThisMachine (and zoom out), then mutate A's live
    // evidence to promoted RelayQuic while away. Pressing Back must restore the earlier viewport
    // AND show the CURRENT updated evidence (never stale pre-handoff evidence), while a detached
    // window keeps completely independent navigation.
    press(&mut rt, MAP_ZOOM_IN_KEY);
    rt.frame(1.0 / 60.0);
    let mut detached_key = None;
    rt.update(|w, tx| {
        let snap = w.network_map.snapshot().clone();
        if let Some(map) = w.network_map.window_mut(&MapTarget::InPlace) {
            map.select(MapSelection::ThisMachine, &snap);
        }
        detached_key = w.open_network_map_window(&MapTarget::InPlace, tx);
    });
    rt.frame(1.0 / 60.0);
    press(&mut rt, MAP_ZOOM_OUT_KEY);
    rt.frame(1.0 / 60.0);
    let detached_key = detached_key.expect("detached window opened");
    let detached_target = MapTarget::Detached(detached_key);

    // Mutate Studio A to promoted RelayQuic while on ThisMachine.
    let mut promoted = rt.state.settings.serving.live_connections().to_vec();
    for c in &mut promoted {
        if c.peer_fingerprint == STUDIO_FP && c.connection_id == "A" {
            c.primary = Some(PathInstance {
                path_id: "studio-a-back-current".to_owned(),
                kind: ServingPathKind::RelayQuic,
                this_device_carrier: Some(RelayLegCarrier::Udp),
                remote_carrier: Some(RelayLegCarrier::Udp),
                last_response_age_ms: Some(1_000),
                latency: PathLatencyReading::Measured {
                    smoothed_ms: 47,
                    sample_age_ms: 1_000,
                },
                loss: PathLossReading::Unavailable,
                traffic_counters: None,
                tailscale_match: None,
            });
            c.backups.clear();
            c.backup_evidence = BackupEvidence::Complete;
        }
    }
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 2,
            connections: promoted,
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);

    press(&mut rt, MAP_BACK_KEY);
    rt.frame(1.0 / 60.0);
    {
        let map = rt.state.network_map.window(&MapTarget::InPlace).unwrap();
        assert!(matches!(map.selection, MapSelection::Connection { .. }));
        assert!(
            (map.graph.camera().scale() - zoomed_in_scale).abs() < 0.01,
            "Back must restore the previous viewport scale ({zoomed_in_scale}), got {}",
            map.graph.camera().scale()
        );
        assert!(
            map.graph
                .edges()
                .iter()
                .any(|e| e.id.as_str() == format!("conn-leg:local:out:{STUDIO_FP}:Studio:A")),
            "Back must display current promoted relay evidence rather than stale direct evidence"
        );
        let inspector_text = collect_all_text(&rt, MAP_INSPECTOR_KEY);
        assert!(
            inspector_text.contains("47 ms") && inspector_text.contains("Relay"),
            "Back inspector must show current promoted evidence: {inspector_text}"
        );
    }
    assert_eq!(
        rt.state
            .network_map
            .window(&detached_target)
            .unwrap()
            .selection,
        MapSelection::ThisMachine,
        "detached window must keep independent navigation from in-place Back"
    );

    press(&mut rt, MAP_FORWARD_KEY);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        MapSelection::ThisMachine
    );
}

#[test]
fn keyboard_navigation_focus_recovery_spoken_labels_polite_announcements_reduced_motion_and_no_colour()
 {
    use super::model::{MapPresentation, MapSelection};
    use super::view::{
        MAP_ANNOUNCEMENT_KEY, MAP_HANDOFF_EMPHASIS_KEY, MAP_NOTICE_KEY, list_backup_key,
    };
    use rune::{Key, KeyEvent, Mods};
    use shaman_client_model::commands::SemanticCommandId;
    use shaman_protocol::{
        BackupEvidence, ConnectionWorkState, LocalConnectivitySnapshot, PathInstance,
        PathLatencyReading, PathLossReading, RelayLegCarrier, ServingPathKind,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    // Verify platform-aware semantic chords via chords::network_map_command.
    let cmd_f = KeyEvent {
        key: Key::Text("f".into()),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    };
    let ctrl_f = KeyEvent {
        key: Key::Text("f".into()),
        mods: Mods {
            ctrl: true,
            ..Mods::default()
        },
    };
    let logo_f = KeyEvent {
        key: Key::Text("f".into()),
        mods: Mods {
            logo: true,
            ..Mods::default()
        },
    };
    assert_eq!(
        crate::chords::network_map_command(Platform::Mac, &cmd_f),
        Some(SemanticCommandId::NetworkMapSearch)
    );
    assert_eq!(
        crate::chords::network_map_command(Platform::Mac, &ctrl_f),
        None
    );
    assert_eq!(
        crate::chords::network_map_command(Platform::Windows, &ctrl_f),
        Some(SemanticCommandId::NetworkMapSearch)
    );
    assert_eq!(
        crate::chords::network_map_command(Platform::Windows, &logo_f),
        None
    );

    // Behavioural Reduce Motion test: compare normal motion vs system Reduce Motion on handoff.
    let run_handoff = |reduced_motion: bool| {
        let mut rt = Opening::new().open().rt;
        rt.set_viewport((1120.0, 780.0), 2.0);
        rt.set_system_reduced_motion(reduced_motion);
        rt.update(|w, _| {
            crate::scenes::pose_network_map_crowded(w, 5, MapPresentation::Graph);
        });
        rt.frame(1.0 / 60.0);
        let mut conns = rt.state.settings.serving.live_connections().to_vec();
        for c in &mut conns {
            if c.peer_fingerprint == STUDIO_FP && c.connection_id == "A" {
                c.primary = Some(PathInstance {
                    path_id: "studio-a-relay-motion".to_owned(),
                    kind: ServingPathKind::RelayQuic,
                    this_device_carrier: Some(RelayLegCarrier::Udp),
                    remote_carrier: Some(RelayLegCarrier::Udp),
                    last_response_age_ms: Some(1_000),
                    latency: PathLatencyReading::Measured {
                        smoothed_ms: 50,
                        sample_age_ms: 1_000,
                    },
                    loss: PathLossReading::Unavailable,
                    traffic_counters: None,
                    tailscale_match: None,
                });
                c.work_state = ConnectionWorkState::CarryingWork;
                c.backup_evidence = BackupEvidence::Complete;
            }
        }
        rt.update(|w, tx| {
            w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
                server_epoch: 1,
                revision: 2,
                connections: conns,
                ..Default::default()
            });
            tx.animated();
        });
        rt.frame(1.0 / 60.0);
        let el = element(&rt, MAP_HANDOFF_EMPHASIS_KEY);
        (el.opacity, el.scale)
    };
    let (normal_opacity, normal_scale) = run_handoff(false);
    let (reduced_opacity, reduced_scale) = run_handoff(true);
    assert!(
        normal_opacity < 1.0 && normal_scale < 1.0,
        "under normal motion, handoff emphasis animates in (opacity < 1.0, scale < 1.0), got opacity={normal_opacity}, scale={normal_scale}"
    );
    assert_eq!(
        (reduced_opacity, reduced_scale),
        (1.0, 1.0),
        "under Reduce Motion, handoff emphasis suppresses entrance animation (opacity == 1.0, scale == 1.0)"
    );

    let mut rt = Opening::new().open().rt;
    rt.set_viewport((1120.0, 780.0), 2.0);
    rt.set_system_reduced_motion(true);
    rt.update(|w, _| {
        crate::scenes::pose_network_map_crowded(w, 5, MapPresentation::Graph);
    });
    rt.frame(1.0 / 60.0);

    // Routine measurement update (latency 14ms -> 15ms) must NOT trigger a polite announcement.
    let mut routine_conns = rt.state.settings.serving.live_connections().to_vec();
    for c in &mut routine_conns {
        if c.peer_fingerprint == STUDIO_FP
            && c.connection_id == "A"
            && let Some(p) = &mut c.primary
        {
            p.latency = PathLatencyReading::Measured {
                smoothed_ms: 15,
                sample_age_ms: 3_000,
            };
        }
    }
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 2,
            connections: routine_conns.clone(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .announcement
            .is_none(),
        "routine latency measurement must not trigger a polite announcement"
    );

    // Meaningful change (handoff of selected A from Direct QUIC to Relay QUIC) MUST announce politely.
    for c in &mut routine_conns {
        if c.peer_fingerprint == STUDIO_FP && c.connection_id == "A" {
            c.primary = Some(PathInstance {
                path_id: "studio-a-relay".to_owned(),
                kind: ServingPathKind::RelayQuic,
                this_device_carrier: Some(RelayLegCarrier::Udp),
                remote_carrier: Some(RelayLegCarrier::Udp),
                last_response_age_ms: Some(1_000),
                latency: PathLatencyReading::Measured {
                    smoothed_ms: 50,
                    sample_age_ms: 1_000,
                },
                loss: PathLossReading::Unavailable,
                traffic_counters: None,
                tailscale_match: None,
            });
            c.work_state = ConnectionWorkState::CarryingWork;
            c.backup_evidence = BackupEvidence::Complete;
        }
    }
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 3,
            connections: routine_conns,
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    let ann_el = element(&rt, MAP_ANNOUNCEMENT_KEY);
    assert_eq!(ann_el.role, "status");
    let ann_text = collect_all_text(&rt, MAP_ANNOUNCEMENT_KEY);
    assert!(
        ann_text.contains("Connection A moved to"),
        "meaningful handoff must announce politely: {ann_text}"
    );

    // Keyboard shortcuts: 'l' switches to List (keeping selection), individually reachable backup row
    // has structured spoken label, 'g' switches back to Graph, arrow key moves to nearby machine.
    let key_ev = |key: Key| KeyEvent {
        key,
        mods: Mods::default(),
    };
    rt.update(|w, tx| {
        assert!(w.handle_network_map_key(&key_ev(Key::Text("l".into())), tx));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .presentation,
        MapPresentation::List
    );
    let backup_row = element(&rt, &list_backup_key("A", "studio-a-relay-backup"));
    assert_eq!(backup_row.role, "button");
    assert!(
        backup_row
            .label
            .as_deref()
            .unwrap_or("")
            .contains("Validated")
            && backup_row
                .label
                .as_deref()
                .unwrap_or("")
                .contains("52 milliseconds"),
        "validated backup row must be individually reachable with spoken label: {:?}",
        backup_row.label
    );

    rt.update(|w, tx| {
        assert!(w.handle_network_map_key(&key_ev(Key::Text("g".into())), tx));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .presentation,
        MapPresentation::Graph
    );

    // Centre on This machine with 'c', then press Right arrow to move to a nearby machine.
    rt.update(|w, tx| {
        assert!(w.handle_network_map_key(&key_ev(Key::Text("c".into())), tx));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        MapSelection::ThisMachine
    );
    rt.update(|w, tx| {
        assert!(w.handle_network_map_key(&key_ev(Key::Right), tx));
    });
    rt.frame(1.0 / 60.0);
    assert!(
        matches!(
            rt.state
                .network_map
                .window(&MapTarget::InPlace)
                .unwrap()
                .selection,
            MapSelection::Machine { .. }
        ),
        "arrow key must navigate from This machine to a nearby machine"
    );

    // Focus/selection recovery on machine removal: removing all remotes falls back cleanly
    // to ThisMachine with a polite status notice instead of stranding selection.
    rt.update(|w, _| {
        crate::fixtures::remotes(w, Vec::new());
        crate::fixtures::peers(w, Vec::new());
        w.reconcile_network_map();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state
            .network_map
            .window(&MapTarget::InPlace)
            .unwrap()
            .selection,
        MapSelection::ThisMachine,
        "removing selected machine must recover selection to This machine"
    );
    let notice = element(&rt, MAP_NOTICE_KEY);
    assert_eq!(notice.role, "status");
}

#[test]
fn crowded_scenes_render_cleanly_on_mac_windows_and_linux() {
    for scene_name in [
        "network-map-crowded-26",
        "network-map-crowded-26-list",
        "network-map-crowded-100",
    ] {
        for platform in [Platform::Mac, Platform::Windows, Platform::Linux] {
            let mut rt = Opening::new().open().rt;
            rt.set_viewport((1120.0, 780.0), 2.0);
            crate::testing::pose(&mut rt, scene_name);
            rt.update(|w, _| w.platform = platform);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.find(super::view::MAP_ROOT_KEY).is_some(),
                "scene {scene_name} must render root on {platform:?}"
            );
            assert!(
                rt.find(MAP_INSPECTOR_KEY).is_some(),
                "scene {scene_name} must render inspector on {platform:?}"
            );
        }
    }
}

#[test]
fn handoff_emphasis_expires_on_timer_and_clears_on_selection_change_and_connection_end() {
    use super::model::{MapPresentation, MapSelection};
    use super::view::MAP_HANDOFF_EMPHASIS_KEY;
    use shaman_protocol::{
        BackupEvidence, ConnectionWorkState, LocalConnectivitySnapshot, PathInstance,
        PathLatencyReading, PathLossReading, RelayLegCarrier, ServingPathKind,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    let mut rt = Opening::new().open().rt;
    rt.set_viewport((1120.0, 780.0), 2.0);
    // Inject a millisecond-scale timing via Window::timings instead of assuming a hardcoded default.
    let emphasis_duration = std::time::Duration::from_millis(200);
    rt.update(|w, _| {
        w.timings.network_map_handoff_emphasis = emphasis_duration;
        crate::scenes::pose_network_map_crowded(w, 5, MapPresentation::Graph);
    });
    rt.frame(1.0 / 60.0);

    let set_a_path =
        |rt: &mut rune::Runtime<crate::window::Window>, rev: u64, kind: ServingPathKind| {
            let mut conns = rt.state.settings.serving.live_connections().to_vec();
            for c in &mut conns {
                if c.peer_fingerprint == STUDIO_FP && c.connection_id == "A" {
                    c.primary = Some(PathInstance {
                        path_id: format!("studio-a-{rev}"),
                        kind,
                        this_device_carrier: kind.is_relay().then_some(RelayLegCarrier::Udp),
                        remote_carrier: kind.is_relay().then_some(RelayLegCarrier::Udp),
                        last_response_age_ms: Some(1_000),
                        latency: PathLatencyReading::Measured {
                            smoothed_ms: if kind.is_relay() { 48 } else { 14 },
                            sample_age_ms: 1_000,
                        },
                        loss: PathLossReading::Unavailable,
                        traffic_counters: None,
                        tailscale_match: None,
                    });
                    c.work_state = ConnectionWorkState::CarryingWork;
                    c.backup_evidence = BackupEvidence::Complete;
                }
            }
            rt.update(|w, _| {
                w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
                    server_epoch: 1,
                    revision: rev,
                    connections: conns,
                    ..Default::default()
                });
            });
            rt.frame(1.0 / 60.0);
        };

    // 1. Promote A -> emphasis banner appears, remains mid-duration, then expires cleanly
    //    after Timings::network_map_handoff_emphasis through the normal frame poll loop.
    set_a_path(&mut rt, 2, ServingPathKind::RelayQuic);
    assert!(
        rt.find(MAP_HANDOFF_EMPHASIS_KEY).is_some(),
        "handoff promotion must show the emphasis banner"
    );
    rt.frame(emphasis_duration.as_secs_f64() * 0.4);
    assert!(
        rt.find(MAP_HANDOFF_EMPHASIS_KEY).is_some(),
        "emphasis banner should still be visible mid-duration"
    );
    rt.frame(emphasis_duration.as_secs_f64() * 0.7);
    assert!(
        rt.find(MAP_HANDOFF_EMPHASIS_KEY).is_none(),
        "emphasis banner must expire and clear after its configured Timings duration"
    );

    // 2. Promote back to DirectQuic -> changing selection clears the banner immediately.
    set_a_path(&mut rt, 3, ServingPathKind::DirectQuic);
    assert!(rt.find(MAP_HANDOFF_EMPHASIS_KEY).is_some());
    rt.update(|w, _| {
        let snap = w.network_map.snapshot().clone();
        if let Some(map) = w.network_map.window_mut(&MapTarget::InPlace) {
            map.select(MapSelection::ThisMachine, &snap);
        }
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find(MAP_HANDOFF_EMPHASIS_KEY).is_none(),
        "changing selection must clear handoff emphasis immediately"
    );

    // 3. Return to A via Back, promote A again, then end connection A -> banner clears immediately.
    rt.update(|w, tx| {
        w.network_map_step_back(&MapTarget::InPlace, tx);
    });
    rt.frame(1.0 / 60.0);
    set_a_path(&mut rt, 4, ServingPathKind::RelayQuic);
    assert!(rt.find(MAP_HANDOFF_EMPHASIS_KEY).is_some());
    let without_a: Vec<_> = rt
        .state
        .settings
        .serving
        .live_connections()
        .iter()
        .filter(|c| !(c.peer_fingerprint == STUDIO_FP && c.connection_id == "A"))
        .cloned()
        .collect();
    rt.update(|w, _| {
        w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
            server_epoch: 1,
            revision: 5,
            connections: without_a,
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find(MAP_HANDOFF_EMPHASIS_KEY).is_none(),
        "ending the emphasised connection must clear handoff emphasis immediately"
    );
}
