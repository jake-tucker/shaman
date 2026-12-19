//! Automated tests for the desktop network map (`#1277`) at the viewer and model boundaries.

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::events::ManagedEvent;
use shaman_protocol::settings::SettingGroup;
use shaman_protocol::{
    ActiveConnectionDetail, Outlook, Peer, PeerActivePath, PeerGrant, PeerGrantPreset,
    PostureCeiling, Remote, RemoteConnectivitySnapshot, RemoteStatus, ServingPathKind, StatedGrant,
    Way,
};

use super::model::{
    AccessStanding, EvidenceStanding, IncomingConnectivity, MapFilter, MapPresentation,
    MapSelection, OutgoingConnectivity,
};
use super::{MapTarget, NETWORK_MAP_BUTTON_KEY, detached_layout, view};
use crate::platform::Platform;
use crate::run::{Ask, own::OwnRequest};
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
        active_paths: paths,
        paired_at: None,
        last_seen_at: None,
        grant: StatedGrant::from(grant),
        identity: None,
    }
}

fn assert_only_passive_local_reads(asks: &[Ask]) {
    for ask in asks {
        assert!(
            matches!(
                ask,
                Ask::Own(OwnRequest::ReadPassiveServingDiagnostics { .. })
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
fn enter_from_sidebar_footer_preserves_outlook_session_and_restores_focus_without_probes() {
    let studio = make_remote(
        "Studio",
        STUDIO_FP,
        RemoteStatus::Available,
        Some(operate_grant()),
    );
    let (mut rt, mut replies) = attach_with_pairings(vec![studio], Vec::new());

    rt.update(|w, tx| {
        crate::fixtures::turned(w, Outlook::Remote("Studio".to_owned()));
        w.focus_main_foot(tx);
    });
    rt.frame(1.0 / 60.0);
    let outlook_before = rt.state.model.outlook().clone();
    let open_before = rt.state.model.open().route().cloned();

    // Enter from the sidebar footer button.
    press(&mut rt, NETWORK_MAP_BUTTON_KEY);
    assert!(rt.state.network_map_open());
    assert!(rt.find(view::MAP_ROOT_KEY).is_some());
    assert!(rt.find(view::MAP_GRAPH_KEY).is_some());
    assert!(rt.find(view::MAP_INSPECTOR_KEY).is_some());

    // Outlook and session are preserved; opening the map may only read the passive loopback
    // snapshot and must never trigger probes, dials, or discovery.
    assert_eq!(rt.state.model.outlook(), &outlook_before);
    assert_eq!(rt.state.model.open().route().cloned(), open_before);
    let asks = asked(&mut replies);
    assert_eq!(asks.len(), 1);
    assert_only_passive_local_reads(&asks);

    // Close the network map and verify outlook, session, and return focus are restored.
    press(&mut rt, view::MAP_CLOSE_KEY);
    assert!(!rt.state.network_map_open());
    assert_eq!(rt.state.model.outlook(), &outlook_before);
    assert_eq!(rt.state.model.open().route().cloned(), open_before);
    assert!(asked(&mut replies).is_empty());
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

    // Open Settings -> Orchestration and press the actual "Show on network map" button on the
    // paired remote card.
    rt.update(|w, tx| {
        w.open_settings(tx);
        w.settings.group = SettingGroup::Orchestration;
        w.land_passive_serving_diagnostics(None, Vec::new());
    });
    rt.frame(1.0 / 60.0);
    let _ = asked(&mut replies);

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
    assert_eq!(asks.len(), 1);
    assert_only_passive_local_reads(&asks);

    // Closing returns to settings.
    press(&mut rt, view::MAP_CLOSE_KEY);
    assert!(!rt.state.network_map_open());
    assert!(rt.state.settings.is_open());

    // Now press the actual "Show on network map" button on the paired peer card.
    let peer_btn_key = crate::settings::peers::part_key("peer-studio", "show-on-map");
    rt.update(|w, tx| {
        w.settings.group = SettingGroup::Orchestration;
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
    assert_eq!(asks.len(), 1);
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
        AccessStanding::Allowed(operate_grant().summary())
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
        w.land_passive_serving_diagnostics(None, vec![connected_obs]);
    });
    rt.frame(1.0 / 60.0);

    let snap = rt.state.network_map.snapshot();
    assert_eq!(
        snap.outgoing(STUDIO_FP, "Studio").unwrap().connectivity,
        OutgoingConnectivity::Connected {
            path_summary: "Direct · QUIC".to_owned()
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
        w.land_passive_serving_diagnostics(None, Vec::new());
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
        w.land_passive_serving_diagnostics(None, Vec::new());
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
    assert_eq!(asks.len(), 1);
    assert_only_passive_local_reads(&asks);

    // Focus selection on in-place window vs mutate detached window independently.
    rt.update(|w, tx| {
        let snap = w.network_map.snapshot().clone();
        let in_place = w.network_map.window_mut(&MapTarget::InPlace).unwrap();
        in_place.fit_all(tx);
        in_place.select(
            MapSelection::Outgoing {
                fingerprint: STUDIO_FP.to_owned(),
                alias: "Studio".to_owned(),
            },
            &snap,
        );
        in_place.focus_selection(tx);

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

    // First open requests passive loopback diagnostics.
    press(&mut rt, NETWORK_MAP_BUTTON_KEY);
    let asks = asked(&mut replies);
    assert_eq!(asks.len(), 1);
    assert_only_passive_local_reads(&asks);

    // Land a passive observation showing Studio connected.
    let mut connected_obs = RemoteConnectivitySnapshot {
        remote: "Studio".to_owned(),
        ..Default::default()
    };
    connected_obs.selected_work_path = Some(ServingPathKind::DirectQuic);
    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(None, vec![connected_obs]);
    });
    assert_eq!(
        rt.state
            .network_map
            .snapshot()
            .outgoing(STUDIO_FP, "Studio")
            .unwrap()
            .connectivity,
        OutgoingConnectivity::Connected {
            path_summary: "Direct · QUIC".to_owned()
        }
    );

    // Close and reopen: must request a fresh passive loopback snapshot, and an empty fresh
    // snapshot must clear the previous Connected state back to Idle.
    press(&mut rt, view::MAP_CLOSE_KEY);
    let _ = asked(&mut replies);
    press(&mut rt, NETWORK_MAP_BUTTON_KEY);
    let asks = asked(&mut replies);
    assert_eq!(asks.len(), 1);
    assert_only_passive_local_reads(&asks);

    rt.update(|w, _| {
        w.land_passive_serving_diagnostics(None, Vec::new());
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
